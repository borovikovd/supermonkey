use std::collections::HashMap;
use std::path::Path;

use crate::db::{AccountRecord, DraftRecord, NewOp, OpRecord, StoreError, WriteTx};
use crate::gmail::{Format, Gmail, GmailError, Outcome, Priority as GmailPriority};
use crate::mime::DRAFT_HEADER;
use crate::model::{
    AccountId, DraftId, GmailDraftId, GmailMessageId, GmailThreadId, GmailWrite, OpKind,
};

use super::super::drafts::{
    CarriedSource, build_draft_mime, carried_sources_needing_download,
    has_carried_sources_needing_download,
};
use super::super::events::Effect;
use super::super::files::sanitize_filename;
use super::super::ops_payload::{DraftOpPayload, DraftOpPayloadRef};
use super::super::writer_state::WriterState;
use super::draft_reconcile::list_all_draft_stubs;
use super::ops::{OpOutcome, classify_error, delete_op_now};
use super::worker::AccountSlot;

async fn fetch_carried_attachment(
    slot: &AccountSlot,
    gmail: &Gmail,
    gmail_msg_id: Option<&GmailMessageId>,
    source: CarriedSource,
    priority: GmailPriority,
) -> Result<Option<Result<Vec<u8>, String>>, GmailError> {
    match source {
        CarriedSource::MessageAttachment(aid) => {
            let Some((_, gmid, rec)) = slot
                .env
                .pool
                .read(move |db| db.attachment(aid))
                .await
                .ok()
                .flatten()
            else {
                return Ok(None);
            };
            if let Some(existing) = rec.local_path
                && Path::new(&existing).exists()
            {
                return Ok(Some(Err(existing)));
            }
            let Some(gatt_id) = rec.gmail_att_id else {
                return Ok(None);
            };
            Ok(Some(Ok(gmail
                .get_attachment(&gmid, &gatt_id, priority)
                .await?)))
        }
        CarriedSource::GmailDraftAttachment(gatt_id) => {
            let Some(gmid) = gmail_msg_id else {
                return Ok(None);
            };
            Ok(Some(Ok(gmail
                .get_attachment(gmid, &gatt_id, priority)
                .await?)))
        }
    }
}

async fn store_carried_bytes(
    slot: &AccountSlot,
    draft_id: &DraftId,
    att_id: String,
    filename: String,
    fetched: Vec<u8>,
) -> Option<(String, String)> {
    let files = slot.env.files.clone();
    let did = draft_id.clone();
    tokio::task::spawn_blocking(move || {
        let clean = sanitize_filename(&filename);
        let stored = files.store_carried(&did, &att_id, &clean, &fetched).ok()?;
        Some((att_id, stored.to_string_lossy().into_owned()))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn download_carried_draft_attachments(
    slot: &AccountSlot,
    gmail: &Gmail,
    draft_id: DraftId,
    priority: GmailPriority,
) -> Result<Option<DraftRecord>, GmailError> {
    let Some(draft) = slot
        .env
        .pool
        .read(move |db| db.draft(&draft_id))
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    if draft.account != slot.account {
        return Ok(None);
    }
    if !has_carried_sources_needing_download(&draft) {
        return Ok(Some(draft));
    }

    let DraftRecord {
        id: did,
        attachments,
        lifecycle,
        ..
    } = draft;
    let missing = carried_sources_needing_download(attachments);
    let gmail_msg_id = lifecycle.gmail_message_id;
    let mut downloaded = Vec::new();
    for (att_id, source, filename) in missing {
        match fetch_carried_attachment(slot, gmail, gmail_msg_id.as_ref(), source, priority).await?
        {
            Some(Err(existing_path)) => downloaded.push((att_id, existing_path)),
            Some(Ok(fetched)) => {
                if let Some(pair) = store_carried_bytes(slot, &did, att_id, filename, fetched).await
                {
                    downloaded.push(pair);
                }
            }
            None => {}
        }
    }

    if downloaded.is_empty() {
        return Ok(slot
            .env
            .pool
            .read(move |db| db.draft(&did))
            .await
            .ok()
            .flatten());
    }
    Ok(persist_carried_paths(slot, did, downloaded).await)
}

async fn persist_carried_paths(
    slot: &AccountSlot,
    did: DraftId,
    downloaded: Vec<(String, String)>,
) -> Option<DraftRecord> {
    slot.write_sync("store downloaded carried attachment paths", move |tx, _| {
        let Some(mut rec) = tx.read().draft(&did)? else {
            return Ok(None);
        };
        let mut by_id: HashMap<String, String> = downloaded.into_iter().collect();
        let mut changed = false;
        for att in &mut rec.attachments {
            if att.path.is_none()
                && let Some(p) = by_id.remove(&att.id)
            {
                att.path = Some(p);
                changed = true;
            }
        }
        if changed {
            tx.put_draft(&rec)?;
        }
        Ok(Some(rec))
    })
    .await
    .flatten()
}

pub(super) async fn execute_draft_op(
    slot: &AccountSlot,
    gmail: &Gmail,
    op: &OpRecord,
) -> OpOutcome {
    let Ok(payload) = op.parse_payload::<DraftOpPayload>() else {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    };
    match op.kind {
        OpKind::DraftUpsert => execute_draft_upsert(slot, gmail, op, payload.draft_id).await,
        OpKind::DraftDelete => {
            execute_draft_delete(
                slot,
                gmail,
                op,
                &payload.draft_id,
                payload.gmail_draft_id.as_ref(),
            )
            .await
        }
        OpKind::Modify | OpKind::CreateLabel | OpKind::TrashMessage => {
            delete_op_now(slot, op.id).await;
            OpOutcome::Done
        }
    }
}

async fn execute_draft_upsert(
    slot: &AccountSlot,
    gmail: &Gmail,
    op: &OpRecord,
    draft_id: DraftId,
) -> OpOutcome {
    let draft =
        match download_carried_draft_attachments(slot, gmail, draft_id, GmailPriority::P1).await {
            Ok(Some(draft)) => draft,
            Ok(None) => {
                delete_op_now(slot, op.id).await;
                return OpOutcome::Done;
            }
            Err(err) => return classify_error(slot, op.id, err).await,
        };
    if draft.in_outbox || draft.lifecycle.waits_for.is_some() {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    }

    let local_draft = draft.id.clone();
    let old_gid = draft.lifecycle.gmail_draft_id.clone();
    match write_draft_to_gmail(slot, gmail, draft, GmailPriority::P1).await {
        Ok(ids) => {
            let acct = slot.account;
            let op_id = op.id;
            slot.write_sync("save synced draft ids", move |tx, state| {
                tx.delete_op(op_id, acct)?;
                reconcile_synced_draft_ids(tx, state, acct, &local_draft, old_gid.as_ref(), ids)
            })
            .await;
            OpOutcome::Done
        }
        Err(WriteDraftError::Gmail(err)) => classify_error(slot, op.id, err).await,
        Err(WriteDraftError::Build(_)) => {
            delete_op_now(slot, op.id).await;
            OpOutcome::Done
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "reconciles local draft, outbox ownership, and orphan deletion after drafts.create/update"
)]
fn reconcile_synced_draft_ids(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    acct: AccountId,
    local_draft: &DraftId,
    old_gid: Option<&GmailDraftId>,
    ids: (GmailDraftId, Option<GmailMessageId>, Option<GmailThreadId>),
) -> Result<(), StoreError> {
    let (remote_draft, remote_msg, remote_thread) = ids;
    match tx.read().draft(local_draft)? {
        Some(mut rec) if !rec.in_outbox => {
            let superseded = rec.lifecycle.gmail_draft_id.as_ref() != old_gid
                && rec.lifecycle.gmail_draft_id.as_ref() != Some(&remote_draft);
            if superseded {
                attach_created_id_to_delete(tx, acct, local_draft, &remote_draft)?;
                state.emit(Effect::KickOps(acct));
            } else {
                rec.lifecycle
                    .record_gmail_ids(remote_draft, remote_msg, remote_thread);
                tx.put_draft(&rec)?;
            }
        }
        other => {
            let owned_by_outbox = tx.read().outbox_unsent(acct)?.iter().any(|ob| {
                ob.item.draft == *local_draft
                    && ob.item.gmail_draft_id.as_ref() == Some(&remote_draft)
            });
            let own =
                other.filter(|rec| rec.lifecycle.gmail_draft_id.as_ref() == Some(&remote_draft));
            if !owned_by_outbox {
                if let Some(mut rec) = own {
                    rec.lifecycle
                        .record_gmail_ids(remote_draft, remote_msg, remote_thread);
                    tx.put_draft(&rec)?;
                } else {
                    attach_created_id_to_delete(tx, acct, local_draft, &remote_draft)?;
                    state.emit(Effect::KickOps(acct));
                }
            }
        }
    }
    Ok(())
}

fn attach_created_id_to_delete(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    draft_id: &DraftId,
    gmail_draft_id: &GmailDraftId,
) -> Result<(), StoreError> {
    for op in tx.read().all_ops(account)? {
        if op.kind == OpKind::DraftDelete && op.draft_id.as_ref() == Some(draft_id) {
            tx.delete_op(op.id, account)?;
            break;
        }
    }
    tx.queue_op(&NewOp {
        account,
        kind: OpKind::DraftDelete,
        draft_id: Some(draft_id),
        gmail_draft_id: Some(gmail_draft_id),
        payload: &DraftOpPayloadRef {
            draft_id,
            gmail_draft_id: Some(gmail_draft_id),
        },
    })?;
    Ok(())
}

async fn execute_draft_delete(
    slot: &AccountSlot,
    gmail: &Gmail,
    op: &OpRecord,
    draft_id: &DraftId,
    known_gid: Option<&GmailDraftId>,
) -> OpOutcome {
    let found;
    let target_ids: &[GmailDraftId] = if let Some(gid) = known_gid.or(op.gmail_draft_id.as_ref()) {
        std::slice::from_ref(gid)
    } else {
        found = match find_gmail_drafts_by_local_id(gmail, draft_id, GmailPriority::P1).await {
            Ok(ids) => ids,
            Err(err) => return classify_error(slot, op.id, err).await,
        };
        &found
    };

    for gid in target_ids {
        match gmail.delete_draft(gid, GmailPriority::P1).await {
            Ok(()) => {}
            Err(err) if err.outcome == Outcome::NotFound => {}
            Err(err) => return classify_error(slot, op.id, err).await,
        }
    }
    delete_op_now(slot, op.id).await;
    OpOutcome::Done
}

pub(super) enum WriteDraftError {
    Gmail(GmailError),
    Build(String),
}

fn draft_ids(
    draft: crate::gmail::Draft,
) -> (GmailDraftId, Option<GmailMessageId>, Option<GmailThreadId>) {
    let (remote_msg, remote_thread) = match draft.message {
        Some(m) => (Some(m.id), m.thread_id),
        None => (None, None),
    };
    (draft.id, remote_msg, remote_thread)
}

pub(super) async fn write_draft_to_gmail(
    slot: &AccountSlot,
    gmail: &Gmail,
    draft: DraftRecord,
    priority: GmailPriority,
) -> Result<(GmailDraftId, Option<GmailMessageId>, Option<GmailThreadId>), WriteDraftError> {
    let acct = slot.account;
    let identity = slot
        .env
        .pool
        .read(move |db| Ok::<_, StoreError>(db.account(acct)?.map(AccountRecord::into_identity)))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| WriteDraftError::Build("account missing".to_owned()))?;
    let draft_id = draft.id.clone();
    let thread_id = draft.lifecycle.gmail_thread_id.clone();
    let next_write = draft.lifecycle.next_gmail_write();
    let files = slot.env.files.clone();
    let now = slot.env.clock.now();
    let raw = tokio::task::spawn_blocking(move || build_draft_mime(&files, draft, &identity, now))
        .await
        .map_err(|err| WriteDraftError::Build(err.to_string()))?
        .map_err(WriteDraftError::Build)?;

    let resolved = resolve_gmail_write(gmail, next_write, &draft_id, priority).await?;
    if let Some(gid) = resolved {
        match gmail
            .update_draft(&gid, &raw, thread_id.as_ref(), priority)
            .await
        {
            Ok(updated) => return Ok(draft_ids(updated)),
            Err(err) if err.outcome == Outcome::NotFound => {}
            Err(err) => return Err(WriteDraftError::Gmail(err)),
        }
    }

    let local_draft = draft_id.clone();
    slot.write_sync(
        "mark gmail_create_sent before drafts.create",
        move |tx, _| {
            if let Some(mut rec) = tx.read().draft(&local_draft)? {
                rec.lifecycle.mark_create_sent();
                tx.put_draft(&rec)?;
            }
            Ok(())
        },
    )
    .await;

    create_or_recover_draft(
        slot,
        gmail,
        DraftTarget {
            id: &draft_id,
            thread_id: thread_id.as_ref(),
        },
        &raw,
        priority,
    )
    .await
}

async fn resolve_gmail_write(
    gmail: &Gmail,
    next_write: GmailWrite,
    draft_id: &DraftId,
    priority: GmailPriority,
) -> Result<Option<GmailDraftId>, WriteDraftError> {
    match next_write {
        GmailWrite::Update(gid) => Ok(Some(gid)),
        GmailWrite::Recover => {
            let found = find_gmail_drafts_by_local_id(gmail, draft_id, priority)
                .await
                .map_err(WriteDraftError::Gmail)?;
            for extra in found.iter().skip(1) {
                super::super::log_err(
                    "delete duplicate recovered draft",
                    gmail.delete_draft(extra, priority).await,
                );
            }
            Ok(found.into_iter().next())
        }
        GmailWrite::Create => Ok(None),
    }
}

struct DraftTarget<'a> {
    id: &'a DraftId,
    thread_id: Option<&'a GmailThreadId>,
}

async fn create_or_recover_draft(
    slot: &AccountSlot,
    gmail: &Gmail,
    target: DraftTarget<'_>,
    raw: &[u8],
    priority: GmailPriority,
) -> Result<(GmailDraftId, Option<GmailMessageId>, Option<GmailThreadId>), WriteDraftError> {
    let draft_id = target.id;
    let thread_id = target.thread_id;
    match gmail.create_draft(raw, thread_id, priority).await {
        Ok(created) => Ok(draft_ids(created)),
        Err(err) if err.outcome == Outcome::NotFound && thread_id.is_some() => {
            let local_draft = draft_id.clone();
            slot.write_sync("clear missing thread id from draft", move |tx, _| {
                if let Some(mut rec) = tx.read().draft(&local_draft)? {
                    rec.lifecycle.gmail_thread_id = None;
                    tx.put_draft(&rec)?;
                }
                Ok(())
            })
            .await;
            let created = gmail
                .create_draft(raw, None, priority)
                .await
                .map_err(WriteDraftError::Gmail)?;
            Ok(draft_ids(created))
        }
        Err(err) if err.outcome == Outcome::NoResponse => {
            let found = find_gmail_drafts_by_local_id(gmail, draft_id, priority)
                .await
                .map_err(WriteDraftError::Gmail)?;
            for extra in found.iter().skip(1) {
                super::super::log_err(
                    "delete duplicate recovered draft after noResponse",
                    gmail.delete_draft(extra, priority).await,
                );
            }
            if let Some(gid) = found.into_iter().next() {
                let updated = gmail
                    .update_draft(&gid, raw, thread_id, priority)
                    .await
                    .map_err(WriteDraftError::Gmail)?;
                Ok(draft_ids(updated))
            } else {
                Err(WriteDraftError::Gmail(err))
            }
        }
        Err(err) => Err(WriteDraftError::Gmail(err)),
    }
}

async fn find_gmail_drafts_by_local_id(
    gmail: &Gmail,
    draft_id: &DraftId,
    priority: GmailPriority,
) -> Result<Vec<GmailDraftId>, GmailError> {
    let stubs = list_all_draft_stubs(gmail, priority).await?;
    let mut matches = Vec::new();
    for stub in stubs {
        let full = match gmail.get_draft(&stub.id, Format::Metadata, priority).await {
            Ok(d) => d,
            Err(err) if err.outcome == Outcome::NotFound => continue,
            Err(err) => return Err(err),
        };
        let hdr = full
            .message
            .as_ref()
            .and_then(|m| m.header(DRAFT_HEADER))
            .map(str::trim);
        if hdr == Some(draft_id.as_str()) {
            matches.push(full.id);
        }
    }
    Ok(matches)
}
