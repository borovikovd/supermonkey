use std::collections::HashSet;
use std::sync::Arc;

use uuid::Uuid;

use crate::db::{DraftAttachmentItem, DraftRecord, NewNotice, StoreError, WriteTx};
use crate::gmail::{Format, Gmail, GmailError, Outcome, Priority as GmailPriority};
use crate::mime::{parse_message, snippet_text};
use crate::model::{
    AccountId, Addr, DraftId, DraftKind, DraftLifecycle, GmailDraftId, GmailMessageId,
    GmailThreadId, Millis, NoticeKind, OpKind, Rev, gmail_draft_aim, gmail_draft_kind,
};

use super::super::events::Effect;
use super::super::writer_state::WriterState;
use super::ingest::{current_rev, resolve_cid_images};
use super::manager::paginate;
use super::worker::AccountSlot;

#[derive(Debug)]
struct RemoteDraftData {
    gmail_draft_id: GmailDraftId,
    gmail_message_id: Option<GmailMessageId>,
    gmail_thread_id: Option<GmailThreadId>,
    sm_draft_id: Option<DraftId>,
    from: Option<Addr>,
    to: Vec<Addr>,
    cc: Vec<Addr>,
    bcc: Vec<Addr>,
    subject: String,
    body_html: String,
    quote_html: Option<String>,
    snippet: String,
    in_reply_to: Option<String>,
    references: Vec<String>,
    updated_at: Millis,
    attachments: Vec<DraftAttachmentItem>,
}

async fn fetch_remote_draft(
    gmail: &Gmail,
    gid: &GmailDraftId,
    priority: GmailPriority,
) -> Result<Option<RemoteDraftData>, GmailError> {
    let draft = match gmail.get_draft(gid, Format::Full, priority).await {
        Ok(d) => d,
        Err(err) if err.outcome == Outcome::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let Some(msg) = draft.message else {
        return Ok(None);
    };
    let Some(payload) = msg.payload else {
        return Ok(None);
    };
    let mut parsed = parse_message(payload);
    let cids = resolve_cid_images(gmail, &msg.id, &mut parsed.parts, priority, false).await?;
    let attachments: Vec<DraftAttachmentItem> = parsed
        .parts
        .into_iter()
        .filter(|p| !p.is_inline)
        .map(|p| DraftAttachmentItem {
            id: Uuid::new_v4().to_string(),
            filename: p.filename,
            mime_type: p.mime_type,
            size: p.size,
            path: None,
            source: None,
            gmail_att_id: p.attachment_id,
        })
        .collect();
    let body = parsed.raw_body.to_draft(&cids);
    let snippet = snippet_text(&body.html);
    Ok(Some(RemoteDraftData {
        gmail_draft_id: draft.id,
        gmail_message_id: Some(msg.id),
        gmail_thread_id: msg.thread_id,
        sm_draft_id: parsed.headers.draft_id,
        from: parsed.headers.from.into_iter().next(),
        to: parsed.headers.to,
        cc: parsed.headers.cc,
        bcc: parsed.headers.bcc,
        subject: parsed.headers.subject,
        body_html: body.html,
        quote_html: body.quote_html,
        snippet,
        in_reply_to: parsed.headers.in_reply_to,
        references: parsed.headers.references,
        updated_at: msg
            .internal_date
            .or(parsed.headers.date)
            .unwrap_or(Millis(0)),
        attachments,
    }))
}

pub(super) async fn list_all_draft_stubs(
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<Vec<crate::gmail::Draft>, GmailError> {
    paginate(|token| async move {
        let page = gmail.list_drafts(token.as_ref(), priority).await?;
        Ok((page.drafts, page.next_page_token))
    })
    .await
}

async fn check_remote_draft(
    slot: &AccountSlot,
    stub: crate::gmail::Draft,
    skip_ids: &HashSet<GmailDraftId>,
) -> Option<(Option<Rev>, GmailDraftId)> {
    if skip_ids.contains(&stub.id) {
        return None;
    }
    let acct = slot.account;
    let stub_id = stub.id;
    let stub_msg_id = stub.message.map(|m| m.id);
    slot.env
        .pool
        .read(move |db| {
            let Some(d) = db.draft_by_gmail(acct, &stub_id)? else {
                return Ok::<_, StoreError>(Some((None, stub_id)));
            };
            let msg_matches = stub_msg_id
                .as_ref()
                .zip(d.lifecycle.gmail_message_id.as_ref())
                .is_some_and(|(m, gid)| m == gid);
            let has_upsert = db.has_draft_upsert(&d.id)?;
            if msg_matches || has_upsert {
                Ok(None)
            } else {
                Ok(Some((Some(d.rev), stub_id)))
            }
        })
        .await
        .ok()
        .flatten()
}

async fn load_skip_draft_ids(slot: &AccountSlot) -> HashSet<GmailDraftId> {
    let acct = slot.account;
    slot.env
        .pool
        .read(move |db| {
            let mut ids = db.outbox_gmail_draft_ids(acct)?;
            for op in db.all_ops(acct)? {
                if op.kind == OpKind::DraftDelete
                    && let Some(gid) = op.gmail_draft_id
                {
                    ids.insert(gid);
                }
            }
            Ok::<_, StoreError>(ids)
        })
        .await
        .unwrap_or_default()
}

pub(crate) async fn reconcile_drafts_with_gmail(
    slot: &AccountSlot,
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<Vec<GmailThreadId>, GmailError> {
    let start_rev = current_rev(&slot.env.pool).await;
    let remote_stubs = list_all_draft_stubs(gmail, priority).await?;
    let remote_ids: Arc<HashSet<GmailDraftId>> =
        Arc::new(remote_stubs.iter().map(|d| d.id.clone()).collect());
    let skip_ids = load_skip_draft_ids(slot).await;

    let mut missing_threads = Vec::new();
    let mut duplicates_to_delete = Vec::new();
    let acct = slot.account;

    for stub in remote_stubs {
        let before_rev = current_rev(&slot.env.pool).await;
        let Some((existing_rev, stub_id)) = check_remote_draft(slot, stub, &skip_ids).await else {
            continue;
        };
        let Some(remote) = fetch_remote_draft(gmail, &stub_id, priority).await? else {
            continue;
        };
        let remote_ids_ref = Arc::clone(&remote_ids);
        let action = slot
            .write_sync("ingest remote draft", move |tx, state| {
                ingest_remote_draft_tx(
                    tx,
                    state,
                    acct,
                    remote,
                    &remote_ids_ref,
                    before_rev,
                    existing_rev,
                )
            })
            .await;
        match action {
            Some(RemoteDraftAction::NeedThread(gtid)) => missing_threads.push(gtid),
            Some(RemoteDraftAction::DeleteDuplicate(gid)) => duplicates_to_delete.push(gid),
            Some(RemoteDraftAction::None) | None => {}
        }
    }

    for dup in duplicates_to_delete {
        if let Err(err) = gmail.delete_draft(&dup, priority).await
            && err.outcome != Outcome::NotFound
        {
            super::super::log_err::<(), _>("delete duplicate Gmail draft", Err(err));
        }
    }
    slot.write_sync("prune deleted remote drafts", move |tx, state| {
        prune_deleted_remote_drafts(tx, state, acct, &remote_ids, start_rev)
    })
    .await;
    Ok(missing_threads)
}

pub(crate) async fn reload_single_draft_from_gmail(
    slot: &AccountSlot,
    gmail: &Gmail,
    draft_id: DraftId,
    gmail_draft_id: &GmailDraftId,
    priority: GmailPriority,
) {
    let before_rev = current_rev(&slot.env.pool).await;
    let Ok(Some(remote)) = fetch_remote_draft(gmail, gmail_draft_id, priority).await else {
        return;
    };
    let acct = slot.account;
    slot.write_sync("reload draft from Gmail", move |tx, state| {
        let Some(local) = tx.read().draft(&draft_id)? else {
            return Ok(());
        };
        if local.in_outbox
            || local.rev > before_rev
            || tx.read().has_draft_upsert(&local.id)?
            || state.is_draft_open(&local.id)
        {
            return Ok(());
        }
        apply_remote_draft_update(tx, acct, Some(local), remote)?;
        Ok(())
    })
    .await;
}

enum RemoteDraftAction {
    None,
    NeedThread(GmailThreadId),
    DeleteDuplicate(GmailDraftId),
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "checks delete/outbox guards, duplicate X-Supermonkey-Draft, open composer conflict, and local edits"
)]
fn ingest_remote_draft_tx(
    tx: &mut WriteTx<'_>,
    state: &WriterState,
    account: AccountId,
    remote: RemoteDraftData,
    all_remote_ids: &HashSet<GmailDraftId>,
    before_rev: Rev,
    existing_rev: Option<Rev>,
) -> Result<RemoteDraftAction, StoreError> {
    if tx.read().account(account)?.is_none() {
        return Ok(RemoteDraftAction::None);
    }

    let deleting = tx.read().all_ops(account)?.iter().any(|op| {
        op.kind == OpKind::DraftDelete
            && (op.gmail_draft_id.as_ref() == Some(&remote.gmail_draft_id)
                || remote
                    .sm_draft_id
                    .as_ref()
                    .is_some_and(|sid| op.draft_id.as_ref() == Some(sid)))
    });
    if deleting
        || tx
            .read()
            .outbox_gmail_draft_ids(account)?
            .contains(&remote.gmail_draft_id)
    {
        return Ok(RemoteDraftAction::None);
    }

    let existing_by_gid = tx.read().draft_by_gmail(account, &remote.gmail_draft_id)?;
    let existing_by_sm = match &remote.sm_draft_id {
        Some(sid) => tx.read().draft(sid)?,
        None => None,
    };

    if let Some(local) = &existing_by_sm
        && let Some(local_gid) = &local.lifecycle.gmail_draft_id
        && *local_gid != remote.gmail_draft_id
        && all_remote_ids.contains(local_gid)
    {
        return Ok(RemoteDraftAction::DeleteDuplicate(remote.gmail_draft_id));
    }

    let local = existing_by_gid.or(existing_by_sm);
    if let Some(mut rec) = local {
        if rec.in_outbox
            || tx.read().has_draft_upsert(&rec.id)?
            || rec.rev > before_rev
            || existing_rev.is_some_and(|r| rec.rev > r)
        {
            return Ok(RemoteDraftAction::None);
        }
        if state.is_draft_open(&rec.id) {
            let changed = rec.body_html != remote.body_html
                || rec.subject != remote.subject
                || rec.to != remote.to
                || rec.cc != remote.cc
                || rec.bcc != remote.bcc;
            if changed {
                rec.lifecycle.mark_gmail_change_skipped();
                rec.lifecycle.record_gmail_ids(
                    remote.gmail_draft_id,
                    remote.gmail_message_id,
                    remote.gmail_thread_id,
                );
                tx.put_draft(&rec)?;
            }
            return Ok(RemoteDraftAction::None);
        }
        let need_thread = apply_remote_draft_update(tx, account, Some(rec), remote)?;
        return Ok(need_thread.map_or(RemoteDraftAction::None, RemoteDraftAction::NeedThread));
    }

    let need_thread = apply_remote_draft_update(tx, account, None, remote)?;
    Ok(need_thread.map_or(RemoteDraftAction::None, RemoteDraftAction::NeedThread))
}

#[expect(
    clippy::too_many_lines,
    reason = "merges remote draft metadata, target aim, lifecycle state, and existing local attachment paths"
)]
fn apply_remote_draft_update(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    existing: Option<DraftRecord>,
    remote: RemoteDraftData,
) -> Result<Option<GmailThreadId>, StoreError> {
    let mut need_thread = None;
    let thread_id = match &remote.gmail_thread_id {
        Some(gtid) => {
            let found = tx.read().thread_by_gmail(account, gtid)?;
            if found.is_none() {
                need_thread = Some(gtid.clone());
            }
            found
        }
        None => None,
    };

    let (mut kind, target, started_on_latest) = if let Some(tid) = thread_id {
        let thread = tx.read().thread_facts(tid)?;
        let aim = gmail_draft_aim(
            Some(&thread),
            &remote.subject,
            remote.in_reply_to.as_deref(),
            &remote.references,
        );
        let on_latest = match aim.target {
            Some(target_id) => {
                let target_date = thread
                    .messages()
                    .iter()
                    .find(|m| m.id == target_id)
                    .map(|m| m.date);
                thread.latest_live().map(|m| m.id) == Some(target_id)
                    || target_date.is_some_and(|tdate| {
                        !thread
                            .messages()
                            .iter()
                            .any(|m| m.is_live() && m.date > tdate && m.date <= remote.updated_at)
                    })
            }
            None => false,
        };
        (aim.kind, aim.target, on_latest)
    } else if remote.gmail_thread_id.is_some() {
        (gmail_draft_kind(true, &remote.subject), None, false)
    } else {
        (DraftKind::New, None, false)
    };

    let (id, reply_all, mut lifecycle, prev_atts) = if let Some(prev) = existing {
        if prev.thread == thread_id {
            kind = prev.kind;
        }
        (prev.id, prev.reply_all, prev.lifecycle, prev.attachments)
    } else {
        let id = remote
            .sm_draft_id
            .unwrap_or_else(|| DraftId(Uuid::new_v4().to_string()));
        (id, false, DraftLifecycle::kept(), Vec::new())
    };
    lifecycle.keep();
    lifecycle.gmail_change_skipped = false;
    lifecycle.record_gmail_ids(
        remote.gmail_draft_id,
        remote.gmail_message_id,
        remote.gmail_thread_id,
    );

    let attachments: Vec<DraftAttachmentItem> = remote
        .attachments
        .into_iter()
        .map(|mut item| {
            if let Some(prev) = prev_atts
                .iter()
                .find(|p| p.filename == item.filename && p.size == item.size && p.path.is_some())
            {
                item.id.clone_from(&prev.id);
                item.path.clone_from(&prev.path);
                item.source = prev.source;
            }
            item
        })
        .collect();

    tx.put_draft(&DraftRecord {
        id,
        account,
        kind,
        reply_all,
        thread: thread_id,
        target,
        started_on_latest,
        from: remote.from,
        to: remote.to,
        cc: remote.cc,
        bcc: remote.bcc,
        subject: remote.subject,
        body_html: remote.body_html,
        snippet: remote.snippet,
        quote_html: remote.quote_html,
        attachments,
        in_reply_to: remote.in_reply_to,
        references: remote.references,
        updated_at: remote.updated_at,
        lifecycle,
        rev: Rev(0),
        in_outbox: false,
    })?;
    Ok(need_thread)
}

fn prune_deleted_remote_drafts(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    remote_ids: &HashSet<GmailDraftId>,
    start_rev: Rev,
) -> Result<(), StoreError> {
    for mut local in tx.read().drafts_for_account(account)? {
        if local.in_outbox || local.rev > start_rev {
            continue;
        }
        let Some(gid) = &local.lifecycle.gmail_draft_id else {
            continue;
        };
        if remote_ids.contains(gid) || tx.read().has_draft_upsert(&local.id)? {
            continue;
        }
        if state.is_draft_open(&local.id) {
            local.lifecycle.clear_gmail_ids();
            local.lifecycle.gmail_change_skipped = false;
            tx.put_draft(&local)?;
            tx.add_notice(&NewNotice {
                account,
                kind: NoticeKind::DraftGone,
                message: "Draft was sent or deleted elsewhere",
                draft: Some(&local.id),
                thread: local.thread,
            })?;
        } else {
            tx.delete_draft(&local.id)?;
            state.emit(Effect::RemoveDraftFiles(local.id));
        }
    }
    Ok(())
}
