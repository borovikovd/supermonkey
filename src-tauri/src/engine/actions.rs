use std::collections::HashMap;

use crate::db::{
    Db, DraftAttachmentItem, DraftRecord, MessageRecord, NewOp, NewOutbox, StoreError, UndoAction,
    WriteTx,
};
use crate::model::ipc::{
    DraftAttachment, DraftSave, ModifyAction, Setting, SnoozeChange, SplitInfo,
};
use crate::model::query::Query;
use crate::model::{
    AccountId, DraftId, GmailMessageId, LabelDelta, LabelId, Millis, OpKind, OutboxId, PinKind,
    SnoozeEdit, Split, SplitId, SystemLabel, Thread, ThreadChange, ThreadModify, UndoEntryId,
    plan_modify,
};

use super::CoreError;
use super::drafts::{
    CreateDraftArgs, apply_update_fields, build_new_draft, draft_is_untouched,
    has_carried_sources_needing_download, validate_sendable,
};
use super::events::Effect;
use super::outbox::{OutboxEvent, apply_outbox_event_tx};
use super::writer_state::{
    CreateLabelOpPayloadRef, DraftOpPayloadRef, ModifyOpPayloadRef, ThreadChangeRef, WriterState,
};

pub(crate) const SEND_DELAY_MS: i64 = 10_000;

fn require_account(db: Db<'_>, account: AccountId) -> Result<crate::db::AccountRecord, CoreError> {
    db.account(account)?
        .ok_or_else(|| CoreError::other("That account is no longer in Supermonkey"))
}

pub(crate) fn sweep_untouched_drafts(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
) -> Result<(), StoreError> {
    let accounts = tx.read().accounts()?;
    for acct in accounts {
        let drafts = tx.read().drafts_for_account(acct.id)?;
        for mut draft in drafts {
            if draft.in_outbox || draft.lifecycle.is_kept() {
                continue;
            }
            if draft_is_untouched(&draft) {
                discard_draft_record(tx, state, draft)?;
            } else {
                draft.lifecycle.keep();
                tx.put_draft(&draft)?;
            }
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "modify plans per-thread label and snooze deltas, queues ops, and records undo atomically"
)]
pub(crate) fn apply_modify(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    m: ModifyAction,
) -> Result<Option<UndoEntryId>, CoreError> {
    let _acct = require_account(tx.read(), m.account)?;
    let delta = LabelDelta::new(m.add, m.remove).map_err(|e| CoreError::other(e.to_string()))?;
    let snooze_edit = m.snooze.map(|s| match s {
        SnoozeChange::Set(at) => SnoozeEdit::Set(at),
        SnoozeChange::Clear => SnoozeEdit::Clear,
    });
    let mut changes = Vec::new();
    let mut any_op = false;

    for tid in m.threads {
        let Some(row) = tx.read().thread_row(tid)? else {
            continue;
        };
        if row.account != m.account {
            continue;
        }
        let msgs = tx.read().thread_messages(tid)?;
        let thread = Thread::new(msgs.into_iter().map(MessageRecord::into_facts).collect());
        let change = plan_modify(
            ThreadModify {
                thread_id: tid,
                thread: &thread,
                kind: m.kind,
                snooze_before: row.snooze_until,
                snooze_edit,
            },
            &delta,
        );
        if change.is_noop() {
            continue;
        }

        let by_id: HashMap<_, _> = thread.messages().iter().map(|msg| (msg.id, msg)).collect();
        let mut changed_ids: Vec<&GmailMessageId> = Vec::with_capacity(change.messages.len());
        for mc in &change.messages {
            if let Some(msg) = by_id.get(&mc.message) {
                let labels = mc.apply(&msg.labels);
                tx.set_message_labels(msg.id, &labels)?;
                changed_ids.push(&msg.gmail_id);
            }
        }
        if change.snooze_after != change.snooze_before {
            tx.set_thread_snooze(tid, change.snooze_after)?;
        }
        tx.derive_thread(tid)?;

        let gmail_msg_ids: Vec<&GmailMessageId> = if changed_ids.is_empty() {
            Vec::new()
        } else if delta.adds_unread_only() {
            changed_ids
        } else {
            let includes_trashed = delta.remove().iter().any(|l| {
                l.as_str() == SystemLabel::Trash.id() || l.as_str() == SystemLabel::Spam.id()
            });
            let scope_ids: Vec<&GmailMessageId> = thread
                .messages()
                .iter()
                .filter(|msg| !msg.is_draft && (includes_trashed || msg.is_live()))
                .map(|msg| &msg.gmail_id)
                .collect();
            if scope_ids.is_empty() {
                changed_ids
            } else {
                scope_ids
            }
        };

        if !gmail_msg_ids.is_empty() {
            let payload = ModifyOpPayloadRef {
                thread: tid,
                gmail_msg_ids: &gmail_msg_ids,
                add: delta.add(),
                remove: delta.remove(),
                revert: ThreadChangeRef {
                    thread: change.thread,
                    messages: &change.messages,
                    snooze_before: change.snooze_before,
                    snooze_after: change.snooze_after,
                },
            };
            tx.queue_op(&NewOp {
                account: m.account,
                kind: OpKind::Modify,
                draft_id: None,
                gmail_draft_id: None,
                payload: &payload,
            })?;
            any_op = true;
        }
        if m.undoable {
            changes.push(change);
        }
    }

    let undo_id = if m.undoable && !changes.is_empty() {
        Some(tx.record_undo(m.account, None, &UndoAction::Mail { threads: changes })?)
    } else {
        None
    };
    if any_op {
        state.emit(Effect::KickOps(m.account));
    }
    state.emit(Effect::KickSnooze);
    state.emit(Effect::RefreshBadge);
    Ok(undo_id)
}

#[expect(
    clippy::too_many_arguments,
    reason = "create label command unpacks command fields with writer transaction and state"
)]
pub(crate) fn apply_create_label(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    id: &LabelId,
    name: &str,
    apply: Option<ModifyAction>,
) -> Result<Option<UndoEntryId>, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::other("Label name cannot be empty"));
    }
    tx.create_local_label(account, id, trimmed)?;
    state.freshness.bump_labels(account);
    tx.queue_op(&NewOp {
        account,
        kind: OpKind::CreateLabel,
        draft_id: None,
        gmail_draft_id: None,
        payload: &CreateLabelOpPayloadRef {
            local_id: id,
            name: trimmed,
        },
    })?;
    state.emit(Effect::KickOps(account));
    if let Some(modify) = apply {
        return apply_modify(tx, state, modify);
    }
    Ok(None)
}

pub(crate) fn apply_undo(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    entry: Option<UndoEntryId>,
) -> Result<bool, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let rec = match entry {
        Some(id) => tx.read().undo_entry(account, id)?,
        None => tx.read().latest_undo_entry(account)?,
    }
    .ok_or_else(|| CoreError::other("That change can no longer be undone"))?;
    tx.delete_undo(account, rec.id)?;
    match rec.action {
        UndoAction::Mail { threads } => {
            undo_modify(tx, state, account, threads)?;
            Ok(false)
        }
        UndoAction::Pin {
            pin_kind,
            value,
            previous,
        } => {
            let still_there = match previous {
                Some(split) => tx
                    .read()
                    .splits(account)?
                    .iter()
                    .any(|s| s.id == split)
                    .then_some(split),
                None => None,
            };
            if let Some(split) = still_there {
                tx.set_pin(account, pin_kind, &value, split)?;
            } else {
                tx.remove_pin(account, pin_kind, &value)?;
            }
            Ok(false)
        }
        UndoAction::Send { outbox } => undo_send(tx, state, outbox),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "undo modify reverts label changes grouped by delta and restores prior snooze timestamps"
)]
fn undo_modify(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    changes: Vec<ThreadChange>,
) -> Result<(), CoreError> {
    let mut any_op = false;
    for change in changes {
        let Some(row) = tx.read().thread_row(change.thread)? else {
            continue;
        };
        if row.account != account {
            continue;
        }
        let prev_before_undo = row.snooze_until;
        let snooze_now = change.snooze_undone(prev_before_undo);
        let tid = change.thread;
        let msgs = tx.read().thread_messages(tid)?;
        let by_id: HashMap<_, _> = msgs.iter().map(|m| (m.id, m)).collect();
        let mut revert_msgs = Vec::with_capacity(change.messages.len());

        for mc in change.messages {
            let Some(msg) = by_id.get(&mc.message) else {
                continue;
            };
            let Some(mut rev_mc) = mc.reverted(&msg.labels) else {
                continue;
            };
            let labels = rev_mc.apply(&msg.labels);
            tx.set_message_labels(msg.id, &labels)?;
            rev_mc.added.sort_by(|a, b| a.0.cmp(&b.0));
            rev_mc.removed.sort_by(|a, b| a.0.cmp(&b.0));
            revert_msgs.push(rev_mc);
        }
        tx.set_thread_snooze(tid, snooze_now)?;
        tx.derive_thread(tid)?;

        let mut by_delta: HashMap<(&[LabelId], &[LabelId]), Vec<&GmailMessageId>> = HashMap::new();
        for rev_mc in &revert_msgs {
            by_delta
                .entry((rev_mc.added.as_slice(), rev_mc.removed.as_slice()))
                .or_default()
                .push(&rev_mc.gmail_id);
        }

        for ((add, remove), gmail_msg_ids) in by_delta {
            let payload = ModifyOpPayloadRef {
                thread: tid,
                gmail_msg_ids: &gmail_msg_ids,
                add,
                remove,
                revert: ThreadChangeRef {
                    thread: tid,
                    messages: &revert_msgs,
                    snooze_before: prev_before_undo,
                    snooze_after: snooze_now,
                },
            };
            tx.queue_op(&NewOp {
                account,
                kind: OpKind::Modify,
                draft_id: None,
                gmail_draft_id: None,
                payload: &payload,
            })?;
            any_op = true;
        }
    }
    if any_op {
        state.emit(Effect::KickOps(account));
    }
    state.emit(Effect::KickSnooze);
    state.emit(Effect::RefreshBadge);
    Ok(())
}

fn undo_send(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
) -> Result<bool, CoreError> {
    let Some(row) = tx.read().outbox_row(outbox)? else {
        return Err(CoreError::other("That change can no longer be undone"));
    };
    let reopen = row.item.state == crate::model::OutboxState::Waiting && !row.item.undo_requested;
    apply_outbox_event_tx(tx, state, outbox, OutboxEvent::UndoRequested)?;
    Ok(reopen)
}

pub(crate) fn apply_save_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
    save: DraftSave,
) -> Result<(), CoreError> {
    match save {
        DraftSave::Create {
            account,
            kind,
            reply_all,
            thread,
            target,
            started_on_latest,
        } => {
            let _acct = require_account(tx.read(), account)?;
            if tx.read().draft(&draft)?.is_some() {
                return Ok(());
            }
            let new_draft = build_new_draft(
                tx.read(),
                CreateDraftArgs {
                    id: draft,
                    account,
                    kind,
                    reply_all,
                    thread,
                    target,
                    started_on_latest,
                    now: state.clock.now(),
                },
            )?;
            let needs_body = new_draft.lifecycle.waits_for.is_some();
            let tid = new_draft.thread;
            tx.put_draft(&new_draft)?;
            if needs_body && let Some(thread) = tid {
                state.emit(Effect::OpenConversation { account, thread });
            }
        }
        DraftSave::Update {
            fields,
            seen_attachments,
        } => {
            let Some(mut rec) = tx.read().draft(&draft)? else {
                return Ok(());
            };
            if rec.in_outbox {
                return Ok(());
            }
            let removed_paths =
                apply_update_fields(&mut rec, fields, &seen_attachments, state.clock.now());
            tx.put_draft(&rec)?;
            if !removed_paths.is_empty() {
                state.emit(Effect::RemoveDraftFilePaths {
                    draft: rec.id.clone(),
                    paths: removed_paths,
                });
            }
            let untouched = draft_is_untouched(&rec);
            if (!untouched || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
                schedule_draft_upsert(tx, state, rec)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_add_attachment(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: &DraftId,
    item: DraftAttachmentItem,
) -> Result<Option<DraftAttachment>, CoreError> {
    let Some(mut rec) = tx.read().draft(draft)? else {
        return Ok(None);
    };
    if rec.in_outbox {
        return Ok(None);
    }
    let out = DraftAttachment {
        id: item.id.clone(),
        filename: item.filename.clone(),
        mime_type: item.mime_type.clone(),
        size: item.size,
    };
    rec.attachments.push(item);
    rec.updated_at = state.clock.now();
    rec.lifecycle.gmail_change_skipped = false;
    tx.put_draft(&rec)?;
    if (!draft_is_untouched(&rec) || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
        schedule_draft_upsert(tx, state, rec)?;
    }
    Ok(Some(out))
}

pub(crate) fn schedule_draft_upsert(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftRecord,
) -> Result<(), StoreError> {
    let needs_download = has_carried_sources_needing_download(&draft);
    tx.delete_draft_upserts(draft.account, &draft.id)?;
    tx.queue_op(&NewOp {
        account: draft.account,
        kind: OpKind::DraftUpsert,
        draft_id: Some(&draft.id),
        gmail_draft_id: draft.lifecycle.gmail_draft_id.as_ref(),
        payload: &DraftOpPayloadRef {
            draft_id: &draft.id,
            gmail_draft_id: draft.lifecycle.gmail_draft_id.as_ref(),
        },
    })?;
    if needs_download {
        state.emit(Effect::EnsureDraftAttachments {
            account: draft.account,
            draft: draft.id,
        });
    }
    state.emit(Effect::KickOps(draft.account));
    Ok(())
}

pub(crate) fn apply_close_composer(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), CoreError> {
    let rec = tx.read().draft(&draft)?;
    state.drop_open_draft(draft);
    let Some(mut rec) = rec else {
        return Ok(());
    };
    if rec.in_outbox {
        return Ok(());
    }
    if draft_is_untouched(&rec) {
        discard_draft_record(tx, state, rec)?;
        return Ok(());
    }
    let reload_remote = rec.lifecycle.take_gmail_change_skipped();
    rec.lifecycle.keep();
    tx.put_draft(&rec)?;
    if reload_remote && let Some(gid) = rec.lifecycle.gmail_draft_id {
        state.emit(Effect::ReloadDraftFromGmail {
            account: rec.account,
            draft: rec.id,
            gmail_draft_id: gid,
        });
    }
    Ok(())
}

pub(crate) fn apply_send_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<UndoEntryId, CoreError> {
    let Some(mut rec) = tx.read().draft(&draft)? else {
        return Err(CoreError::other("That draft is gone"));
    };
    if rec.in_outbox {
        return Err(CoreError::other("That draft is already sending"));
    }
    if let Err(msg) = validate_sendable(&rec) {
        return Err(CoreError::other(msg));
    }
    state.drop_open_draft(draft);
    rec.lifecycle.keep();
    rec.lifecycle.gmail_change_skipped = false;
    tx.put_draft(&rec)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    let send_after = Millis(state.clock.now().0.saturating_add(SEND_DELAY_MS));
    let outbox_id = tx.insert_outbox(NewOutbox {
        account: rec.account,
        draft: rec.id,
        thread: rec.thread,
        send_after,
        gmail_draft_id: None,
    })?;
    let undo_id = tx.record_undo(
        rec.account,
        Some(outbox_id),
        &UndoAction::Send { outbox: outbox_id },
    )?;
    state.emit(Effect::KickOutbox(rec.account));
    Ok(undo_id)
}

pub(crate) fn apply_discard_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), CoreError> {
    let rec = tx.read().draft(&draft)?;
    state.drop_open_draft(draft);
    let Some(rec) = rec else {
        return Ok(());
    };
    if rec.in_outbox {
        return Ok(());
    }
    discard_draft_record(tx, state, rec)?;
    Ok(())
}

fn discard_draft_record(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    rec: DraftRecord,
) -> Result<(), StoreError> {
    tx.delete_draft(&rec.id)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    if rec.lifecycle.gmail_draft_id.is_some() || rec.lifecycle.gmail_create_sent {
        tx.queue_op(&NewOp {
            account: rec.account,
            kind: OpKind::DraftDelete,
            draft_id: Some(&rec.id),
            gmail_draft_id: rec.lifecycle.gmail_draft_id.as_ref(),
            payload: &DraftOpPayloadRef {
                draft_id: &rec.id,
                gmail_draft_id: rec.lifecycle.gmail_draft_id.as_ref(),
            },
        })?;
        state.emit(Effect::KickOps(rec.account));
    }
    state.emit(Effect::RemoveDraftFiles(rec.id));
    Ok(())
}

pub(crate) fn apply_close_toast(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
) -> Result<(), CoreError> {
    apply_outbox_event_tx(tx, state, outbox, OutboxEvent::ToastClosed)?;
    Ok(())
}

pub(crate) fn apply_setting(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    setting: Setting,
) -> Result<(), CoreError> {
    match setting {
        Setting::RemoteImages { on } => {
            tx.set_setting(None, crate::model::SettingKey::RemoteImages, on)?;
        }
        Setting::Muted { account, on } => {
            let _acct = require_account(tx.read(), account)?;
            tx.set_setting(Some(account), crate::model::SettingKey::Muted, on)?;
            state.emit(Effect::RefreshBadge);
        }
    }
    Ok(())
}

pub(crate) fn apply_pin(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    kind: PinKind,
    value: &str,
    split: SplitId,
) -> Result<UndoEntryId, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = value.trim();
    let normalized = match kind {
        PinKind::Sender | PinKind::Domain => trimmed.to_ascii_lowercase(),
        PinKind::Label => trimmed.to_owned(),
    };
    let prev = tx.set_pin(account, kind, &normalized, split)?;
    let undo_id = tx.record_undo(
        account,
        None,
        &UndoAction::Pin {
            pin_kind: kind,
            value: normalized,
            previous: prev,
        },
    )?;
    Ok(undo_id)
}

pub(crate) fn apply_save_splits(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    splits: Vec<SplitInfo>,
    deleted: &[SplitId],
) -> Result<(), CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let mut converted = Vec::with_capacity(splits.len());
    for (idx, s) in splits.into_iter().enumerate() {
        if s.kind == crate::model::SplitKind::Custom
            && !s.query.trim().is_empty()
            && let Err(err) = Query::parse_rule(&s.query)
        {
            return Err(CoreError::split_rule(s.id, err.to_string()));
        }
        converted.push(Split {
            id: s.id,
            name: s.name,
            kind: s.kind,
            position: i32::try_from(idx).unwrap_or(i32::MAX),
            query: s.query,
            enabled: s.enabled,
            hide_when_empty: s.hide_when_empty,
        });
    }
    tx.save_splits(account, &converted, deleted)?;
    Ok(())
}

pub(crate) fn apply_remove_account(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
) -> Result<(), CoreError> {
    let Some(acct) = tx.read().account(account)? else {
        return Ok(());
    };
    let drafts = tx.read().drafts_for_account(account)?;
    let outbox_rows = tx.read().outbox_for_account(account)?;
    for d in drafts {
        state.drop_open_draft(d.id.clone());
        state.emit(Effect::RemoveDraftFiles(d.id));
    }
    for o in outbox_rows {
        state.emit(Effect::RemoveDraftFiles(o.item.draft));
    }
    let files = tx.read().attachment_files(account)?;
    if !files.is_empty() {
        state.emit(Effect::RemoveAttachmentFiles(files));
    }
    state.emit(Effect::CancelAccountListings(account));
    state.freshness.clear_account(account);
    tx.remove_account(account)?;
    state.emit(Effect::RemoveAccount {
        account,
        email: acct.email,
    });
    state.emit(Effect::RefreshBadge);
    state.emit(Effect::KickSnooze);
    Ok(())
}
