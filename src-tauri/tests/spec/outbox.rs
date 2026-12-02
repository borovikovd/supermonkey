use supermonkey_lib::spec::outbox::{
    OutboxCommand, OutboxEvent, OutboxNotice, OutboxSnapshot, step,
};
use supermonkey_lib::spec::vocabulary::{GmailDraftId, GmailMessageId, GmailThreadId, OutboxState};

const fn waiting(gmail_draft_id: Option<GmailDraftId>) -> OutboxSnapshot {
    OutboxSnapshot {
        state: OutboxState::Waiting,
        undo_requested: false,
        toast_closed: false,
        delayed: false,
        gmail_draft_id,
        sent_message_id: None,
    }
}

fn mid() -> GmailMessageId {
    GmailMessageId("m1".to_owned())
}

fn tid() -> GmailThreadId {
    GmailThreadId("t1".to_owned())
}

fn did() -> GmailDraftId {
    GmailDraftId("d1".to_owned())
}

#[test]
fn waiting_transitions_cover_due_defer_undo_and_toast() {
    let w = waiting(None);
    let (s, cmd) = step(w.clone(), OutboxEvent::DeferredOffline);
    let deferred = s.unwrap();
    assert!(deferred.delayed, "offline sets delayed");
    assert_eq!(cmd, OutboxCommand::Persist);

    let (s, cmd) = step(deferred, OutboxEvent::Due);
    let sending = s.unwrap();
    assert_eq!(sending.state, OutboxState::Sending);
    assert!(sending.delayed, "due preserves delayed until sent");
    assert_eq!(cmd, OutboxCommand::Persist);

    let (s, cmd) = step(w.clone(), OutboxEvent::UndoRequested);
    assert!(s.is_none(), "waiting undo removes outbox row");
    assert_eq!(cmd, OutboxCommand::CancelToDraft { notice: None });

    let (s, cmd) = step(w, OutboxEvent::ToastClosed);
    assert!(s.unwrap().toast_closed, "toast_closed is persisted");
    assert_eq!(cmd, OutboxCommand::Persist);
}

#[test]
fn sending_held_undo_resolves_across_all_outcomes() {
    let sending = OutboxSnapshot {
        state: OutboxState::Sending,
        undo_requested: false,
        toast_closed: false,
        delayed: false,
        gmail_draft_id: Some(did()),
        sent_message_id: None,
    };
    let (held, cmd) = step(sending, OutboxEvent::UndoRequested);
    let held = held.unwrap();
    assert!(held.undo_requested, "undo held while sending");
    assert_eq!(cmd, OutboxCommand::Persist);

    let (s, cmd) = step(
        held.clone(),
        OutboxEvent::SendSucceeded {
            message_id: mid(),
            thread_id: tid(),
        },
    );
    assert!(s.is_none(), "held undo deletes row after send");
    assert_eq!(cmd, OutboxCommand::TrashSentAndDelete { message_id: mid() });

    let (s, cmd) = step(
        held.clone(),
        OutboxEvent::DraftWriteFailed {
            transient: true,
            message: "503".to_owned(),
        },
    );
    assert!(s.is_none(), "held undo cancels on transient write failure");
    assert_eq!(
        cmd,
        OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        }
    );

    let (s, cmd) = step(held.clone(), OutboxEvent::AuthFailed);
    assert!(s.is_none(), "held undo cancels on auth failure");
    assert_eq!(
        cmd,
        OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        }
    );

    let (s, cmd) = step(held, OutboxEvent::SendRejected("bad".to_owned()));
    assert!(s.is_none(), "rejected send cancels back to draft");
    assert_eq!(
        cmd,
        OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Failed("bad".to_owned())),
        }
    );
}

#[test]
fn uncertain_probes_and_toast_closed_sent_transitions() {
    let mut s = waiting(Some(did()));
    s.state = OutboxState::Sending;
    let (u, _) = step(s, OutboxEvent::SendUncertain);
    let u = u.unwrap();
    assert_eq!(u.state, OutboxState::Sending);

    let (retry, cmd) = step(u.clone(), OutboxEvent::ProbeDraftPresent);
    assert_eq!(retry.unwrap().state, OutboxState::Sending);
    assert_eq!(cmd, OutboxCommand::RetrySend);

    let (u_held, _) = step(u.clone(), OutboxEvent::UndoRequested);
    let (gone, cmd) = step(u_held.unwrap(), OutboxEvent::ProbeDraftPresent);
    assert!(gone.is_none(), "held undo cancels when probe finds draft");
    assert_eq!(
        cmd,
        OutboxCommand::CancelToDraft {
            notice: Some(OutboxNotice::Undone),
        }
    );

    let (sent_unknown, cmd) = step(u.clone(), OutboxEvent::ProbeDraftMissing);
    let sent_unknown = sent_unknown.unwrap();
    assert_eq!(sent_unknown.state, OutboxState::Sent);
    assert!(
        sent_unknown.sent_message_id.is_none(),
        "missing draft probe leaves sent_message_id unknown"
    );
    assert_eq!(cmd, OutboxCommand::Persist);

    let (closed, cmd) = step(sent_unknown, OutboxEvent::ToastClosed);
    assert!(closed.is_none(), "closing sent toast removes outbox");
    assert_eq!(cmd, OutboxCommand::DeleteRowAndUndo);

    let (u_closed, _) = step(u, OutboxEvent::ToastClosed);
    let (done, cmd) = step(u_closed.unwrap(), OutboxEvent::ProbeDraftMissing);
    assert!(
        done.is_none(),
        "missing probe with closed toast deletes row"
    );
    assert_eq!(cmd, OutboxCommand::DeleteRowAndUndo);
}
