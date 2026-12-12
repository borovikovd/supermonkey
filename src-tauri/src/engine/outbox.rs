use crate::db::{NewNotice, NewOp, NewOutbox, OutboxItem, StoreError, UndoAction, WriteTx};
use crate::model::{
    AccountId, DraftId, GmailDraftId, GmailMessageId, Millis, NoticeKind, OpKind, OutboxId,
    OutboxState, SystemLabel, ThreadId, UndoEntryId,
};

use super::draft_actions::schedule_draft_upsert;
use super::events::Effect;
use super::ops_payload::TrashSentOpPayload;
use super::writer_state::WriterState;

const SEND_DELAY_MS: i64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutboxEvent {
    Due,
    DeferredOffline,
    UndoRequested,
    ToastClosed,
    DraftWritten(GmailDraftId),
    DraftWriteFailed { transient: bool, message: String },
    AuthFailed,
    SendSucceeded { message_id: GmailMessageId },
    SendRejected(String),
    SendUncertain,
    ProbeDraftPresent,
    ProbeDraftMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutboxCommand {
    None,
    Persist,
    CancelToDraft { notice: Option<OutboxNotice> },
    TrashSentAndDelete { message_id: GmailMessageId },
    DeleteRowAndUndo,
    FetchSentThread { keep_row: bool },
    RetrySend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutboxNotice {
    Undone,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutboxOutcome {
    Persisted,
    RetrySend,
    Other,
}

#[must_use]
pub(crate) fn step(item: &mut OutboxItem, event: OutboxEvent) -> OutboxCommand {
    match event {
        OutboxEvent::Due => step_due(item),
        OutboxEvent::DeferredOffline => step_deferred(item),
        OutboxEvent::UndoRequested => step_undo(item),
        OutboxEvent::ToastClosed => step_toast_closed(item),
        OutboxEvent::DraftWritten(id) => {
            item.gmail_draft_id = Some(id);
            OutboxCommand::Persist
        }
        OutboxEvent::DraftWriteFailed { transient, message } => {
            step_draft_write_failed(item, transient, message)
        }
        OutboxEvent::AuthFailed => step_auth_failed(item),
        OutboxEvent::SendSucceeded { message_id } => step_send_succeeded(item, message_id),
        OutboxEvent::SendRejected(message) => OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Failed(message)),
        },
        OutboxEvent::SendUncertain => {
            if item.state == OutboxState::Sending {
                OutboxCommand::Persist
            } else {
                OutboxCommand::None
            }
        }
        OutboxEvent::ProbeDraftPresent => step_probe_present(item),
        OutboxEvent::ProbeDraftMissing => step_probe_missing(item),
    }
}

fn step_deferred(item: &mut OutboxItem) -> OutboxCommand {
    if item.state != OutboxState::Waiting || item.delayed {
        OutboxCommand::None
    } else {
        item.delayed = true;
        OutboxCommand::Persist
    }
}

fn step_toast_closed(item: &mut OutboxItem) -> OutboxCommand {
    if item.state == OutboxState::Sent {
        OutboxCommand::DeleteRowAndUndo
    } else if item.toast_closed {
        OutboxCommand::None
    } else {
        item.toast_closed = true;
        OutboxCommand::Persist
    }
}

fn step_probe_present(item: &OutboxItem) -> OutboxCommand {
    if item.state != OutboxState::Sending {
        OutboxCommand::None
    } else if item.undo_requested {
        OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        }
    } else {
        OutboxCommand::RetrySend
    }
}

fn step_probe_missing(item: &mut OutboxItem) -> OutboxCommand {
    if item.state != OutboxState::Sending {
        OutboxCommand::None
    } else if item.toast_closed || item.undo_requested {
        OutboxCommand::DeleteRowAndUndo
    } else {
        item.state = OutboxState::Sent;
        item.delayed = false;
        item.sent_message_id = None;
        OutboxCommand::Persist
    }
}

fn step_due(item: &mut OutboxItem) -> OutboxCommand {
    if item.state != OutboxState::Waiting {
        return OutboxCommand::None;
    }
    if item.undo_requested {
        return OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        };
    }
    item.state = OutboxState::Sending;
    OutboxCommand::Persist
}

fn step_undo(item: &mut OutboxItem) -> OutboxCommand {
    match item.state {
        OutboxState::Waiting => OutboxCommand::CancelToDraft { notice: None },
        OutboxState::Sending => {
            if item.undo_requested {
                OutboxCommand::None
            } else {
                item.undo_requested = true;
                OutboxCommand::Persist
            }
        }
        OutboxState::Sent => match item.sent_message_id.clone() {
            Some(message_id) => OutboxCommand::TrashSentAndDelete { message_id },
            None => OutboxCommand::DeleteRowAndUndo,
        },
    }
}

fn step_draft_write_failed(
    item: &mut OutboxItem,
    transient: bool,
    message: String,
) -> OutboxCommand {
    if !matches!(item.state, OutboxState::Sending | OutboxState::Waiting) {
        return OutboxCommand::None;
    }
    if !transient {
        return OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Failed(message)),
        };
    }
    if item.undo_requested {
        return OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        };
    }
    item.state = OutboxState::Waiting;
    item.delayed = true;
    OutboxCommand::Persist
}

fn step_auth_failed(item: &mut OutboxItem) -> OutboxCommand {
    if item.state == OutboxState::Sent {
        return OutboxCommand::None;
    }
    if item.undo_requested {
        return OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        };
    }
    if item.state == OutboxState::Sending {
        item.state = OutboxState::Waiting;
        item.delayed = true;
        OutboxCommand::Persist
    } else if item.state == OutboxState::Waiting && !item.delayed {
        item.delayed = true;
        OutboxCommand::Persist
    } else {
        OutboxCommand::None
    }
}

fn step_send_succeeded(item: &mut OutboxItem, message_id: GmailMessageId) -> OutboxCommand {
    if item.undo_requested {
        return OutboxCommand::TrashSentAndDelete { message_id };
    }
    if item.toast_closed {
        return OutboxCommand::FetchSentThread { keep_row: false };
    }
    item.state = OutboxState::Sent;
    item.delayed = false;
    item.sent_message_id = Some(message_id);
    OutboxCommand::FetchSentThread { keep_row: true }
}

pub(crate) fn enqueue_outbox_send(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    draft: DraftId,
    thread: Option<ThreadId>,
) -> Result<UndoEntryId, StoreError> {
    let send_after = Millis(state.clock.now().0.saturating_add(SEND_DELAY_MS));
    let outbox_id = tx.insert_outbox(NewOutbox {
        account,
        draft,
        thread,
        send_after,
        gmail_draft_id: None,
    })?;
    let undo_id = tx.record_undo(
        account,
        Some(outbox_id),
        &UndoAction::Send { outbox: outbox_id },
    )?;
    state.emit(Effect::KickOutbox(account));
    Ok(undo_id)
}

pub(crate) fn sweep_outbox_on_launch(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    now: Millis,
) -> Result<(), StoreError> {
    for mut ob in tx.read().outbox_all()? {
        if ob.item.state == OutboxState::Sent {
            delete_outbox_and_draft(tx, state, ob.item)?;
        } else if ob.item.state == OutboxState::Waiting
            && ob.item.send_after < now
            && !ob.item.delayed
        {
            ob.item.delayed = true;
            tx.update_outbox(&ob.item)?;
        }
    }
    Ok(())
}

pub(crate) fn cleanup_landed_outbox(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    thread: ThreadId,
    is_landed: impl Fn(&GmailMessageId) -> bool,
) -> Result<(), StoreError> {
    for ob in tx.read().outbox_for_thread(thread)? {
        if ob.item.state == OutboxState::Sent
            && ob.item.toast_closed
            && ob.item.sent_message_id.as_ref().is_some_and(&is_landed)
        {
            delete_outbox_and_draft(tx, state, ob.item)?;
        }
    }
    Ok(())
}

pub(crate) fn apply_outbox_event_tx(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox_id: OutboxId,
    event: OutboxEvent,
) -> Result<OutboxOutcome, StoreError> {
    let Some(mut rec) = tx.read().outbox_row(outbox_id)? else {
        return Ok(OutboxOutcome::Other);
    };
    let is_toast_close = matches!(event, OutboxEvent::ToastClosed);
    let is_undo = matches!(event, OutboxEvent::UndoRequested);
    let account = rec.item.account;
    let outcome = match step(&mut rec.item, event) {
        OutboxCommand::None => OutboxOutcome::Other,
        OutboxCommand::Persist => {
            tx.update_outbox(&rec.item)?;
            if is_undo {
                state.emit(Effect::KickOutbox(account));
            }
            OutboxOutcome::Persisted
        }
        OutboxCommand::RetrySend => {
            tx.update_outbox(&rec.item)?;
            OutboxOutcome::RetrySend
        }
        OutboxCommand::CancelToDraft { notice } => {
            cancel_to_draft(tx, state, &rec.item, notice.as_ref())?;
            OutboxOutcome::Other
        }
        OutboxCommand::TrashSentAndDelete { message_id } => {
            trash_sent_and_delete(tx, state, rec.item, message_id)?;
            OutboxOutcome::Other
        }
        OutboxCommand::DeleteRowAndUndo => {
            finish_outbox_row(tx, state, rec.item, is_toast_close)?;
            OutboxOutcome::Other
        }
        OutboxCommand::FetchSentThread { keep_row } => {
            if keep_row {
                tx.update_outbox(&rec.item)?;
            } else {
                delete_outbox_and_draft(tx, state, rec.item)?;
            }
            OutboxOutcome::Other
        }
    };
    Ok(outcome)
}

fn delete_outbox_and_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    item: OutboxItem,
) -> Result<(), StoreError> {
    tx.delete_undo_for_outbox(item.account, item.id)?;
    tx.delete_outbox(item.id)?;
    tx.delete_draft(&item.draft)?;
    state.emit(Effect::RemoveDraftFiles(item.draft));
    Ok(())
}

fn trash_sent_and_delete(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    item: OutboxItem,
    message_id: GmailMessageId,
) -> Result<(), StoreError> {
    let account = item.account;
    delete_outbox_and_draft(tx, state, item)?;
    trash_local_sent_message(tx, account, &message_id)?;
    tx.queue_op(&NewOp {
        account,
        kind: OpKind::TrashMessage,
        draft_id: None,
        gmail_draft_id: None,
        payload: &TrashSentOpPayload {
            gmail_msg_id: message_id,
        },
    })?;
    state.emit(Effect::KickOps(account));
    state.emit(Effect::RefreshBadge);
    Ok(())
}

fn finish_outbox_row(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    mut item: OutboxItem,
    is_toast_close: bool,
) -> Result<(), StoreError> {
    tx.delete_undo_for_outbox(item.account, item.id)?;
    let awaiting_thread_msg = is_toast_close
        && item.thread.is_some()
        && item.sent_message_id.as_ref().is_some_and(|gmid| {
            tx.read()
                .message_by_gmail(item.account, gmid)
                .ok()
                .flatten()
                .is_none()
        });
    if awaiting_thread_msg {
        item.toast_closed = true;
        tx.update_outbox(&item)?;
    } else {
        tx.delete_outbox(item.id)?;
        tx.delete_draft(&item.draft)?;
        state.emit(Effect::RemoveDraftFiles(item.draft));
    }
    Ok(())
}

fn cancel_to_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    item: &OutboxItem,
    notice: Option<&OutboxNotice>,
) -> Result<(), StoreError> {
    tx.delete_undo_for_outbox(item.account, item.id)?;
    tx.delete_outbox(item.id)?;
    if let Some(mut draft) = tx.read().draft(&item.draft)? {
        draft.lifecycle.keep();
        tx.put_draft(&draft)?;
        if item.gmail_draft_id.is_none() {
            schedule_draft_upsert(tx, state, draft)?;
        }
    }
    if let Some(n) = notice {
        let (kind, msg) = match n {
            OutboxNotice::Undone => (NoticeKind::SendUndone, ""),
            OutboxNotice::Failed(m) => (NoticeKind::SendFailed, m.as_str()),
        };
        tx.add_notice(&NewNotice {
            account: item.account,
            kind,
            message: msg,
            draft: Some(&item.draft),
            thread: item.thread,
        })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rev;

    fn mid() -> GmailMessageId {
        GmailMessageId("m1".to_owned())
    }

    fn did() -> GmailDraftId {
        GmailDraftId("d1".to_owned())
    }

    fn waiting(gmail_draft_id: Option<GmailDraftId>) -> OutboxItem {
        OutboxItem {
            id: OutboxId(1),
            account: AccountId(1),
            draft: DraftId("draft-1".to_owned()),
            thread: None,
            send_after: Millis(0),
            state: OutboxState::Waiting,
            gmail_draft_id,
            sent_message_id: None,
            undo_requested: false,
            toast_closed: false,
            delayed: false,
            rev: Rev(0),
        }
    }

    #[test]
    fn waiting_transitions_cover_due_defer_undo_and_toast() {
        let mut deferred = waiting(None);
        assert_eq!(
            step(&mut deferred, OutboxEvent::DeferredOffline),
            OutboxCommand::Persist
        );
        assert!(deferred.delayed, "offline sets delayed");

        assert_eq!(
            step(&mut deferred, OutboxEvent::Due),
            OutboxCommand::Persist
        );
        assert_eq!(deferred.state, OutboxState::Sending);
        assert!(deferred.delayed, "due preserves delayed until sent");

        let mut w = waiting(None);
        assert_eq!(
            step(&mut w, OutboxEvent::UndoRequested),
            OutboxCommand::CancelToDraft { notice: None }
        );

        let mut w2 = waiting(None);
        assert_eq!(
            step(&mut w2, OutboxEvent::ToastClosed),
            OutboxCommand::Persist
        );
        assert!(w2.toast_closed, "toast_closed is persisted");
    }

    #[test]
    fn sending_held_undo_resolves_across_all_outcomes() {
        let mut held = waiting(Some(did()));
        held.state = OutboxState::Sending;
        assert_eq!(
            step(&mut held, OutboxEvent::UndoRequested),
            OutboxCommand::Persist
        );
        assert!(held.undo_requested, "undo held while sending");

        let mut a = held.clone();
        assert_eq!(
            step(&mut a, OutboxEvent::SendSucceeded { message_id: mid() }),
            OutboxCommand::TrashSentAndDelete { message_id: mid() }
        );

        let mut b = held.clone();
        assert_eq!(
            step(
                &mut b,
                OutboxEvent::DraftWriteFailed {
                    transient: true,
                    message: "503".to_owned(),
                }
            ),
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            }
        );

        let mut c = held.clone();
        assert_eq!(
            step(&mut c, OutboxEvent::AuthFailed),
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            }
        );

        let mut d = held;
        assert_eq!(
            step(&mut d, OutboxEvent::SendRejected("bad".to_owned())),
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Failed("bad".to_owned())),
            }
        );
    }

    #[test]
    fn uncertain_probes_and_toast_closed_sent_transitions() {
        let mut u = waiting(Some(did()));
        u.state = OutboxState::Sending;
        assert_eq!(
            step(&mut u, OutboxEvent::SendUncertain),
            OutboxCommand::Persist
        );
        assert_eq!(u.state, OutboxState::Sending);

        let mut retry = u.clone();
        assert_eq!(
            step(&mut retry, OutboxEvent::ProbeDraftPresent),
            OutboxCommand::RetrySend
        );
        assert_eq!(retry.state, OutboxState::Sending);

        let mut u_held = u.clone();
        assert_eq!(
            step(&mut u_held, OutboxEvent::UndoRequested),
            OutboxCommand::Persist
        );
        assert_eq!(
            step(&mut u_held, OutboxEvent::ProbeDraftPresent),
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            }
        );

        let mut sent_unknown = u.clone();
        assert_eq!(
            step(&mut sent_unknown, OutboxEvent::ProbeDraftMissing),
            OutboxCommand::Persist
        );
        assert_eq!(sent_unknown.state, OutboxState::Sent);
        assert!(sent_unknown.sent_message_id.is_none());

        assert_eq!(
            step(&mut sent_unknown, OutboxEvent::ToastClosed),
            OutboxCommand::DeleteRowAndUndo
        );

        let mut u_closed = u;
        assert_eq!(
            step(&mut u_closed, OutboxEvent::ToastClosed),
            OutboxCommand::Persist
        );
        assert_eq!(
            step(&mut u_closed, OutboxEvent::ProbeDraftMissing),
            OutboxCommand::DeleteRowAndUndo
        );
    }
}
