use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::db::{OutboxRecord, StoreError};
use crate::gmail::{Backoff, Format, Gmail, GmailError, Outcome, Priority as GmailPriority};
use crate::model::{DraftId, GmailDraftId, GmailThreadId, OutboxId, OutboxState};

use super::super::outbox::{OutboxEvent, OutboxOutcome, apply_outbox_event_tx};
use super::drafts::{WriteDraftError, download_carried_draft_attachments, write_draft_to_gmail};
use super::ops::{OpOutcome, apply_worker_outcome, wait_kick};
use super::queue::FetchPriority;
use super::worker::AccountSlot;

async fn ready_outbox_rows(slot: &AccountSlot) -> Vec<OutboxRecord> {
    let acct = slot.account;
    slot.pool
        .read(move |db| {
            let all = db.outbox_unsent(acct)?;
            let mut ready = Vec::with_capacity(all.len());
            for row in all {
                let waiting_on_body = db
                    .draft(&row.item.draft)?
                    .is_some_and(|d| d.lifecycle.waits_for.is_some());
                if !waiting_on_body {
                    ready.push(row);
                }
            }
            Ok::<_, StoreError>(ready)
        })
        .await
        .unwrap_or_default()
}

pub(crate) async fn run_outbox(slot: Arc<AccountSlot>, cancel: CancellationToken) {
    let mut backoff = Backoff::new();
    let mut wait: Option<Duration> = None;

    loop {
        if cancel.is_cancelled() {
            return;
        }
        let Some(guard) = wait_kick(&slot.outbox_kick, &slot, &mut wait, &cancel).await else {
            return;
        };

        loop {
            if cancel.is_cancelled() {
                drop(guard);
                return;
            }
            let rows = ready_outbox_rows(&slot).await;
            if rows.is_empty() {
                backoff.reset();
                break;
            }

            let now = slot.clock.now();
            let next_row = rows
                .iter()
                .find(|r| r.item.state == OutboxState::Sending)
                .or_else(|| rows.iter().find(|r| r.item.send_after <= now));

            let Some(row) = next_row else {
                if let Some(earliest) = rows.iter().map(|r| r.item.send_after).min() {
                    let ms = u64::try_from(earliest.0.saturating_sub(now.0)).unwrap_or(0);
                    wait = Some(Duration::from_millis(ms.max(1)));
                }
                break;
            };

            if !slot.is_online() {
                if row.item.state == OutboxState::Waiting && !row.item.delayed {
                    apply_outbox_event(&slot, row.item.id, OutboxEvent::DeferredOffline).await;
                }
                break;
            }
            let Some((grant_gen, gmail)) = slot.gmail() else {
                apply_outbox_event(&slot, row.item.id, OutboxEvent::AuthFailed).await;
                break;
            };

            let Some(outcome) = cancel
                .run_until_cancelled(process_outbox_row(&slot, &gmail, row))
                .await
            else {
                drop(guard);
                return;
            };
            if !apply_worker_outcome(&slot, grant_gen, outcome, &mut backoff, &mut wait).await {
                break;
            }
        }
        drop(guard);
    }
}

async fn load_outbox_draft(
    slot: &AccountSlot,
    outbox_id: OutboxId,
    draft_id: DraftId,
) -> Option<crate::db::DraftRecord> {
    let draft = slot
        .pool
        .read(move |db| db.draft(&draft_id))
        .await
        .ok()
        .flatten();
    if draft.is_none() {
        apply_outbox_event(
            slot,
            outbox_id,
            OutboxEvent::SendRejected("Draft is missing".to_owned()),
        )
        .await;
    }
    draft
}

async fn process_outbox_row(slot: &AccountSlot, gmail: &Gmail, row: &OutboxRecord) -> OpOutcome {
    let outbox_id = row.item.id;
    if row.item.state == OutboxState::Sending {
        if let Some(gid) = &row.item.gmail_draft_id {
            return probe_uncertain_outbox(slot, gmail, outbox_id, gid).await;
        }
        if row.item.undo_requested {
            apply_outbox_event(slot, outbox_id, OutboxEvent::ProbeDraftPresent).await;
            return OpOutcome::Done;
        }
    } else if apply_outbox_event(slot, outbox_id, OutboxEvent::Due).await
        != OutboxOutcome::Persisted
    {
        return OpOutcome::Done;
    }

    if let Err(err) =
        download_carried_draft_attachments(slot, gmail, &row.item.draft, GmailPriority::P1).await
    {
        return handle_outbox_draft_write_error(slot, outbox_id, err).await;
    }
    let Some(draft) = load_outbox_draft(slot, outbox_id, row.item.draft.clone()).await else {
        return OpOutcome::Done;
    };

    let gmail_draft_id = match upload_outbox_draft(slot, gmail, outbox_id, draft).await {
        Ok(gid) => gid,
        Err(outcome) => return outcome,
    };
    if is_undo_requested(slot, outbox_id).await {
        apply_outbox_event(slot, outbox_id, OutboxEvent::ProbeDraftPresent).await;
        return OpOutcome::Done;
    }
    send_gmail_draft(slot, gmail, outbox_id, &gmail_draft_id).await
}

async fn upload_outbox_draft(
    slot: &AccountSlot,
    gmail: &Gmail,
    outbox_id: OutboxId,
    draft: crate::db::DraftRecord,
) -> Result<GmailDraftId, OpOutcome> {
    match write_draft_to_gmail(slot, gmail, &draft, GmailPriority::P1).await {
        Ok((remote_draft, remote_msg, remote_thread)) => {
            let local_draft = draft.id;
            let draft_id_copy = remote_draft.clone();
            slot.write_sync("persist outbox gmail draft id", move |tx, state| {
                if let Some(mut rec) = tx.read().draft(&local_draft)? {
                    rec.lifecycle.record_gmail_ids(
                        draft_id_copy.clone(),
                        remote_msg,
                        remote_thread,
                    );
                    tx.put_draft(&rec)?;
                }
                apply_outbox_event_tx(
                    tx,
                    state,
                    outbox_id,
                    OutboxEvent::DraftWritten(draft_id_copy),
                )
            })
            .await;
            Ok(remote_draft)
        }
        Err(WriteDraftError::Gmail(err)) => {
            Err(handle_outbox_draft_write_error(slot, outbox_id, err).await)
        }
        Err(WriteDraftError::Build(message)) => {
            apply_outbox_event(
                slot,
                outbox_id,
                OutboxEvent::DraftWriteFailed {
                    transient: false,
                    message,
                },
            )
            .await;
            Err(OpOutcome::Done)
        }
    }
}

async fn is_undo_requested(slot: &AccountSlot, outbox_id: OutboxId) -> bool {
    slot.pool
        .read(move |db| {
            Ok::<_, StoreError>(
                db.outbox_row(outbox_id)?
                    .is_some_and(|r| r.item.undo_requested),
            )
        })
        .await
        .unwrap_or(false)
}

async fn probe_uncertain_outbox(
    slot: &AccountSlot,
    gmail: &Gmail,
    outbox_id: OutboxId,
    gmail_draft_id: &GmailDraftId,
) -> OpOutcome {
    match gmail
        .get_draft(gmail_draft_id, Format::Minimal, GmailPriority::P1)
        .await
    {
        Ok(_) => {
            if apply_outbox_event(slot, outbox_id, OutboxEvent::ProbeDraftPresent).await
                == OutboxOutcome::RetrySend
            {
                send_gmail_draft(slot, gmail, outbox_id, gmail_draft_id).await
            } else {
                OpOutcome::Done
            }
        }
        Err(err) if err.outcome == Outcome::NotFound => {
            apply_outbox_event(slot, outbox_id, OutboxEvent::ProbeDraftMissing).await;
            slot.kick_poll();
            OpOutcome::Done
        }
        Err(err) if err.is_auth_failed() => {
            apply_outbox_event(slot, outbox_id, OutboxEvent::AuthFailed).await;
            OpOutcome::AuthFailed
        }
        Err(err) => OpOutcome::Retry(err),
    }
}

async fn send_gmail_draft(
    slot: &AccountSlot,
    gmail: &Gmail,
    outbox_id: OutboxId,
    gmail_draft_id: &GmailDraftId,
) -> OpOutcome {
    match gmail.send_draft(gmail_draft_id, GmailPriority::P1).await {
        Ok(sent) => {
            let thread_id = sent
                .thread_id
                .unwrap_or_else(|| GmailThreadId(sent.id.0.clone()));
            apply_outbox_event(
                slot,
                outbox_id,
                OutboxEvent::SendSucceeded {
                    message_id: sent.id,
                    thread_id: thread_id.clone(),
                },
            )
            .await;
            slot.enqueue_fetch(thread_id, Format::Full, FetchPriority::SentThread);
            OpOutcome::Done
        }
        Err(err) if err.outcome == Outcome::Offline => {
            handle_outbox_draft_write_error(slot, outbox_id, err).await
        }
        Err(err) if err.is_transient() => {
            apply_outbox_event(slot, outbox_id, OutboxEvent::SendUncertain).await;
            OpOutcome::Retry(err)
        }
        Err(err) if err.is_auth_failed() => {
            apply_outbox_event(slot, outbox_id, OutboxEvent::AuthFailed).await;
            OpOutcome::AuthFailed
        }
        Err(err) => {
            apply_outbox_event(slot, outbox_id, OutboxEvent::SendRejected(err.detail)).await;
            OpOutcome::Done
        }
    }
}

async fn handle_outbox_draft_write_error(
    slot: &AccountSlot,
    outbox_id: OutboxId,
    err: GmailError,
) -> OpOutcome {
    if err.is_auth_failed() {
        apply_outbox_event(slot, outbox_id, OutboxEvent::AuthFailed).await;
        return OpOutcome::AuthFailed;
    }
    if err.is_transient() {
        apply_outbox_event(
            slot,
            outbox_id,
            OutboxEvent::DraftWriteFailed {
                transient: true,
                message: String::new(),
            },
        )
        .await;
        OpOutcome::Retry(err)
    } else {
        apply_outbox_event(
            slot,
            outbox_id,
            OutboxEvent::DraftWriteFailed {
                transient: false,
                message: err.detail,
            },
        )
        .await;
        OpOutcome::Done
    }
}

async fn apply_outbox_event(
    slot: &AccountSlot,
    outbox_id: OutboxId,
    event: OutboxEvent,
) -> OutboxOutcome {
    slot.write_sync("apply outbox event", move |tx, state| {
        apply_outbox_event_tx(tx, state, outbox_id, event)
    })
    .await
    .unwrap_or(OutboxOutcome::Other)
}
