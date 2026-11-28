use crate::app::contract::{Action, DraftSave, RejectReason, Rejection, Submitted};
use crate::app::effects::AppError;
use crate::app::model::{
    AccountId, ActionNo, DraftId, GmailMessageId, Millis, OpKind, OutboxId, SystemLabel,
    UndoEntryId,
};
use crate::app::usecases::outbox::{
    OutboxCommand, OutboxEvent, OutboxSnapshot, step as step_outbox,
};
use crate::app::usecases::{accounts, splits, triage, workspace};
use crate::infra::store::{Db, NewNotice, NewOp, NewOutbox, StoreError, UndoAction, WriteTx};

use super::drafts::{
    CreateDraftArgs, apply_update_fields, build_new_draft, draft_is_untouched, validate_sendable,
};
use super::events::Effect;
use super::interpreter::{EngineView, execute_effects};
use super::writer_state::{DraftOpPayloadRef, SubOp, TrashSentOpPayload, WriterState};

pub(crate) const SEND_DELAY_MS: i64 = 10_000;

#[derive(Debug)]
struct ActionReject {
    message: String,
    reason: RejectReason,
}

impl ActionReject {
    fn other(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            reason: RejectReason::Other,
        }
    }
}

enum StepErr {
    Reject(ActionReject),
    Store(StoreError),
}

impl From<StoreError> for StepErr {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl From<ActionReject> for StepErr {
    fn from(value: ActionReject) -> Self {
        Self::Reject(value)
    }
}

impl From<AppError<StoreError>> for StepErr {
    fn from(value: AppError<StoreError>) -> Self {
        match value {
            AppError::Refusal(refusal) => Self::Reject(ActionReject {
                message: refusal.message,
                reason: refusal.reason,
            }),
            AppError::Store(err) => Self::Store(err),
        }
    }
}

pub(crate) fn apply_batch(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    batch: Vec<Submitted>,
) -> Result<(), StoreError> {
    let mut last_ack = tx.read().last_action()?;
    for item in &batch {
        if item.n > last_ack {
            state.staged_batch_ns.push(item.n);
        }
    }

    for item in batch {
        if item.n <= last_ack {
            continue;
        }
        last_ack = item.n;
        match item.action {
            Err(bad) => {
                tracing::warn!(n = item.n.0, kind = ?bad.kind, "refused unreadable action");
                state.staged_rejections.push(Rejection {
                    n: item.n,
                    message: "Couldn't do that because of a bug in Supermonkey".to_owned(),
                    reason: RejectReason::Other,
                });
            }
            Ok(action) => {
                let mark = state.effects_mark();
                let res = tx.savepoint(|tx| apply_one(tx, state, item.n, action));
                match res {
                    Ok(()) => {}
                    Err(StepErr::Reject(rej)) => {
                        state.truncate_staged(mark);
                        state.staged_rejections.push(Rejection {
                            n: item.n,
                            message: rej.message,
                            reason: rej.reason,
                        });
                    }
                    Err(StepErr::Store(err)) => return Err(err),
                }
            }
        }
    }

    tx.set_last_action(last_ack)?;
    state.staged_ack = Some(last_ack);
    Ok(())
}

fn apply_one(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    n: ActionNo,
    action: Action,
) -> Result<(), StepErr> {
    let effects = match action {
        Action::Reset => return apply_reset(tx, state),
        Action::Subscribe { sub, key } => workspace::subscribe(&EngineView(tx.read()), sub, key)?,
        Action::Unsubscribe { sub } => workspace::unsubscribe(sub),
        Action::Modify(m) => triage::modify(&EngineView(tx.read()), n, m)?,
        Action::Undo { account, entry } => return apply_undo(tx, state, account, entry),
        Action::CreateLabel {
            account,
            id,
            name,
            apply,
        } => triage::create_label(&EngineView(tx.read()), n, account, id, &name, apply)?,
        Action::SaveDraft { draft, save } => return apply_save_draft(tx, state, draft, save),
        Action::CloseComposer { draft } => return apply_close_composer(tx, state, draft),
        Action::SendDraft { draft } => return apply_send_draft(tx, state, n, draft),
        Action::DiscardDraft { draft } => return apply_discard_draft(tx, state, draft),
        Action::CloseToast { outbox } => return apply_close_toast(tx, state, outbox),
        Action::AckNotice { notice } => workspace::ack_notice(notice),
        Action::SetSetting(setting) => accounts::set_setting(&EngineView(tx.read()), setting)?,
        Action::Pin {
            account,
            kind,
            value,
            split,
        } => splits::pin(&EngineView(tx.read()), n, account, kind, &value, split)?,
        Action::SaveSplits {
            account,
            splits,
            deleted,
        } => splits::save_splits(&EngineView(tx.read()), account, splits, deleted)?,
        Action::RemoveAccount { account } => {
            accounts::remove_account(&EngineView(tx.read()), account)?
        }
        Action::MoreResults { sub } => workspace::more_results(sub),
    };
    execute_effects(tx, state, effects)?;
    Ok(())
}

fn require_account(
    db: Db<'_>,
    account: AccountId,
) -> Result<crate::infra::store::AccountRecord, StepErr> {
    db.account(account)?
        .ok_or_else(|| ActionReject::other("That account is no longer in Supermonkey").into())
}

fn apply_reset(tx: &mut WriteTx<'_>, state: &mut WriterState) -> Result<(), StepErr> {
    state.stage_sub(SubOp::Reset);
    state.emit(Effect::ResetSubs);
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
                tx.put_draft(&draft.as_write())?;
            }
        }
    }
    Ok(())
}

fn apply_undo(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    entry: UndoEntryId,
) -> Result<(), StepErr> {
    let _acct = require_account(tx.read(), account)?;
    let Some(rec) = tx.read().undo_entry(account, entry)? else {
        return Err(ActionReject::other("That change can no longer be undone").into());
    };
    tx.delete_undo(account, entry)?;
    match rec.action {
        UndoAction::Mail { threads } => {
            let effects = triage::undo_modify(&EngineView(tx.read()), account, threads)?;
            execute_effects(tx, state, effects)?;
            Ok(())
        }
        UndoAction::Pin {
            pin_kind,
            value,
            previous,
        } => {
            let effects =
                splits::undo_pin(&EngineView(tx.read()), account, pin_kind, value, previous)?;
            execute_effects(tx, state, effects)?;
            Ok(())
        }
        UndoAction::Send { outbox } => undo_send(tx, state, account, outbox),
    }
}

fn undo_send(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    outbox: OutboxId,
) -> Result<(), StepErr> {
    let Some(mut rec) = tx.read().outbox_row(outbox)? else {
        return Err(ActionReject::other("That change can no longer be undone").into());
    };
    let snap = outbox_snapshot(&rec.item);
    let (next, cmd) = step_outbox(snap, OutboxEvent::UndoRequested);
    match cmd {
        OutboxCommand::CancelToDraft { .. } => {
            tx.delete_outbox(outbox)?;
            keep_cancelled_send_as_draft(tx, state, &rec.item)?;
        }
        OutboxCommand::Persist => {
            if let Some(next_snap) = next {
                apply_outbox_snapshot(&mut rec.item, next_snap);
                tx.update_outbox(&rec.item)?;
                state.emit(Effect::KickOutbox(account));
            }
        }
        OutboxCommand::TrashSentAndDelete { message_id } => {
            tx.delete_outbox(outbox)?;
            tx.delete_draft(&rec.item.draft)?;
            state.emit(Effect::RemoveDraftFiles(rec.item.draft));
            trash_local_sent_message(tx, account, &message_id)?;
            tx.queue_op(&NewOp {
                account,
                action: None,
                kind: OpKind::TrashMessage,
                draft_id: None,
                gmail_draft_id: None,
                payload: &TrashSentOpPayload {
                    gmail_msg_id: message_id,
                },
            })?;
            state.emit(Effect::KickOps(account));
            state.emit(Effect::RefreshBadge);
        }
        OutboxCommand::DeleteRowAndUndo => {
            tx.delete_outbox(outbox)?;
            tx.delete_draft(&rec.item.draft)?;
            state.emit(Effect::RemoveDraftFiles(rec.item.draft));
        }
        OutboxCommand::None | OutboxCommand::FetchSentThread { .. } | OutboxCommand::RetrySend => {}
    }
    Ok(())
}

fn trash_local_sent_message(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    gmail_msg_id: &GmailMessageId,
) -> Result<(), StoreError> {
    let Some(msg) = tx.read().message_by_gmail(account, gmail_msg_id)? else {
        return Ok(());
    };
    let labels = msg
        .labels
        .without(&[SystemLabel::Inbox.label_id()])
        .and(&[SystemLabel::Trash.label_id()]);
    tx.set_message_labels(msg.id, &labels)?;
    tx.derive_thread(msg.thread)?;
    Ok(())
}

fn apply_save_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
    save: DraftSave,
) -> Result<(), StepErr> {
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
            tx.put_draft(&new_draft.as_write())?;
            if needs_body && let Some(thread) = tid {
                state.emit(Effect::OpenConversation { account, thread });
            }
        }
        DraftSave::Update { fields, rev } => {
            let Some(mut rec) = tx.read().draft(&draft)? else {
                return Ok(());
            };
            if rec.in_outbox {
                return Ok(());
            }
            apply_update_fields(&mut rec, fields, rev, state.clock.now());
            tx.put_draft(&rec.as_write())?;
            let untouched = draft_is_untouched(&rec);
            if (!untouched || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
                schedule_draft_upsert(tx, state, rec)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn schedule_draft_upsert(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: crate::infra::store::DraftRecord,
) -> Result<(), StoreError> {
    let needs_download = draft.needs_carried_download();
    tx.delete_draft_upserts(draft.account, &draft.id)?;
    tx.queue_op(&NewOp {
        account: draft.account,
        action: None,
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

fn apply_close_composer(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), StepErr> {
    let rec = tx.read().draft(&draft)?;
    state.stage_sub(SubOp::DropComposer(draft));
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
    tx.put_draft(&rec.as_write())?;
    if reload_remote && let Some(gid) = rec.lifecycle.gmail_draft_id {
        state.emit(Effect::ReloadDraftFromGmail {
            account: rec.account,
            draft: rec.id,
            gmail_draft_id: gid,
        });
    }
    Ok(())
}

fn apply_send_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    n: ActionNo,
    draft: DraftId,
) -> Result<(), StepErr> {
    let Some(mut rec) = tx.read().draft(&draft)? else {
        return Err(ActionReject::other("That draft is gone").into());
    };
    if rec.in_outbox {
        return Err(ActionReject::other("That draft is already sending").into());
    }
    if let Err(msg) = validate_sendable(&rec) {
        return Err(ActionReject::other(msg).into());
    }
    state.stage_sub(SubOp::DropComposer(draft));
    rec.lifecycle.keep();
    rec.lifecycle.gmail_change_skipped = false;
    tx.put_draft(&rec.as_write())?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    let send_after = Millis(state.clock.now().0.saturating_add(SEND_DELAY_MS));
    let outbox_id = tx.insert_outbox(NewOutbox {
        account: rec.account,
        draft: rec.id,
        thread: rec.thread,
        send_after,
        gmail_draft_id: None,
    })?;
    tx.record_undo(
        UndoEntryId(n.0),
        rec.account,
        Some(outbox_id),
        &UndoAction::Send { outbox: outbox_id },
    )?;
    state.emit(Effect::KickOutbox(rec.account));
    Ok(())
}

fn apply_discard_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), StepErr> {
    let rec = tx.read().draft(&draft)?;
    state.stage_sub(SubOp::DropComposer(draft));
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
    rec: crate::infra::store::DraftRecord,
) -> Result<(), StoreError> {
    tx.delete_draft(&rec.id)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    if rec.lifecycle.gmail_draft_id.is_some() || rec.lifecycle.gmail_create_sent {
        tx.queue_op(&NewOp {
            account: rec.account,
            action: None,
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

fn apply_close_toast(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
) -> Result<(), StepErr> {
    let Some(mut rec) = tx.read().outbox_row(outbox)? else {
        return Ok(());
    };
    let snap = outbox_snapshot(&rec.item);
    let (next, cmd) = step_outbox(snap, OutboxEvent::ToastClosed);
    match cmd {
        OutboxCommand::DeleteRowAndUndo => {
            tx.delete_undo_for_outbox(rec.item.account, outbox)?;
            let awaiting_thread_msg = rec.item.thread.is_some()
                && rec.item.sent_message_id.as_ref().is_some_and(|gmid| {
                    tx.read()
                        .message_by_gmail(rec.item.account, gmid)
                        .ok()
                        .flatten()
                        .is_none()
                });
            if awaiting_thread_msg {
                rec.item.toast_closed = true;
                tx.update_outbox(&rec.item)?;
            } else {
                tx.delete_outbox(outbox)?;
                tx.delete_draft(&rec.item.draft)?;
                state.emit(Effect::RemoveDraftFiles(rec.item.draft));
            }
        }
        OutboxCommand::Persist => {
            if let Some(next_snap) = next {
                apply_outbox_snapshot(&mut rec.item, next_snap);
                tx.update_outbox(&rec.item)?;
            }
        }
        OutboxCommand::None
        | OutboxCommand::CancelToDraft { .. }
        | OutboxCommand::TrashSentAndDelete { .. }
        | OutboxCommand::FetchSentThread { .. }
        | OutboxCommand::RetrySend => {}
    }
    Ok(())
}

fn keep_cancelled_send_as_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    item: &crate::infra::store::OutboxItem,
) -> Result<(), StoreError> {
    let Some(mut draft) = tx.read().draft(&item.draft)? else {
        return Ok(());
    };
    draft.lifecycle.keep();
    tx.put_draft(&draft.as_write())?;
    if item.gmail_draft_id.is_none() {
        schedule_draft_upsert(tx, state, draft)?;
    }
    Ok(())
}

pub(crate) fn restore_draft_from_outbox(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
    notice: Option<&crate::app::usecases::outbox::OutboxNotice>,
) -> Result<(), StoreError> {
    let Some(rec) = tx.read().outbox_row(outbox)? else {
        return Ok(());
    };
    tx.delete_undo_for_outbox(rec.item.account, outbox)?;
    tx.delete_outbox(outbox)?;
    keep_cancelled_send_as_draft(tx, state, &rec.item)?;
    if let Some(n) = notice {
        let (kind, msg) = match n {
            crate::app::usecases::outbox::OutboxNotice::Undone => {
                (crate::app::model::NoticeKind::SendUndone, "")
            }
            crate::app::usecases::outbox::OutboxNotice::Failed(m) => {
                (crate::app::model::NoticeKind::SendFailed, m.as_str())
            }
        };
        tx.add_notice(&NewNotice {
            account: rec.item.account,
            kind,
            message: msg,
            draft: Some(&rec.item.draft),
            thread: rec.item.thread,
        })?;
    }
    Ok(())
}

#[must_use]
pub(crate) fn outbox_snapshot(item: &crate::infra::store::OutboxItem) -> OutboxSnapshot {
    OutboxSnapshot {
        state: item.state,
        undo_requested: item.undo_requested,
        toast_closed: item.toast_closed,
        delayed: item.delayed,
        gmail_draft_id: item.gmail_draft_id.clone(),
        sent_message_id: item.sent_message_id.clone(),
    }
}

pub(crate) fn apply_outbox_snapshot(
    item: &mut crate::infra::store::OutboxItem,
    snap: OutboxSnapshot,
) {
    item.state = snap.state;
    item.undo_requested = snap.undo_requested;
    item.toast_closed = snap.toast_closed;
    item.delayed = snap.delayed;
    item.gmail_draft_id = snap.gmail_draft_id;
    item.sent_message_id = snap.sent_message_id;
}
