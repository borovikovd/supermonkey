use super::vocabulary::{GmailDraftId, GmailMessageId, GmailThreadId, OutboxItem, OutboxState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxSnapshot {
    pub state: OutboxState,
    pub undo_requested: bool,
    pub toast_closed: bool,
    pub delayed: bool,
    pub gmail_draft_id: Option<GmailDraftId>,
    pub sent_message_id: Option<GmailMessageId>,
}

impl OutboxSnapshot {
    #[must_use]
    pub fn of(item: &OutboxItem) -> Self {
        Self {
            state: item.state,
            undo_requested: item.undo_requested,
            toast_closed: item.toast_closed,
            delayed: item.delayed,
            gmail_draft_id: item.gmail_draft_id.clone(),
            sent_message_id: item.sent_message_id.clone(),
        }
    }

    pub fn write_to(self, item: &mut OutboxItem) {
        item.state = self.state;
        item.undo_requested = self.undo_requested;
        item.toast_closed = self.toast_closed;
        item.delayed = self.delayed;
        item.gmail_draft_id = self.gmail_draft_id;
        item.sent_message_id = self.sent_message_id;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxEvent {
    Due,
    DeferredOffline,
    UndoRequested,
    ToastClosed,
    DraftWritten(GmailDraftId),
    DraftWriteFailed {
        transient: bool,
        message: String,
    },
    AuthFailed,
    SendSucceeded {
        message_id: GmailMessageId,
        thread_id: GmailThreadId,
    },
    SendRejected(String),
    SendUncertain,
    ProbeDraftPresent,
    ProbeDraftMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxCommand {
    None,
    Persist,
    CancelToDraft { notice: Option<OutboxNotice> },
    TrashSentAndDelete { message_id: GmailMessageId },
    DeleteRowAndUndo,
    FetchSentThread { thread_id: GmailThreadId },
    RetrySend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxNotice {
    Undone,
    Failed(String),
}

#[must_use]
pub fn step(
    mut next: OutboxSnapshot,
    event: OutboxEvent,
) -> (Option<OutboxSnapshot>, OutboxCommand) {
    match event {
        OutboxEvent::Due => step_due(next),
        OutboxEvent::DeferredOffline => step_deferred(next),
        OutboxEvent::UndoRequested => step_undo(next),
        OutboxEvent::ToastClosed => step_toast_closed(next),
        OutboxEvent::DraftWritten(id) => {
            next.gmail_draft_id = Some(id);
            (Some(next), OutboxCommand::Persist)
        }
        OutboxEvent::DraftWriteFailed { transient, message } => {
            step_draft_write_failed(next, transient, message)
        }
        OutboxEvent::AuthFailed => step_auth_failed(next),
        OutboxEvent::SendSucceeded {
            message_id,
            thread_id,
        } => step_send_succeeded(next, message_id, thread_id),
        OutboxEvent::SendRejected(message) => (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Failed(message)),
            },
        ),
        OutboxEvent::SendUncertain => {
            if next.state == OutboxState::Sending {
                (Some(next), OutboxCommand::Persist)
            } else {
                (Some(next), OutboxCommand::None)
            }
        }
        OutboxEvent::ProbeDraftPresent => step_probe_present(next),
        OutboxEvent::ProbeDraftMissing => step_probe_missing(next),
    }
}

fn step_due(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state != OutboxState::Waiting {
        return (Some(next), OutboxCommand::None);
    }
    if next.undo_requested {
        return (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            },
        );
    }
    next.state = OutboxState::Sending;
    (Some(next), OutboxCommand::Persist)
}

fn step_deferred(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state != OutboxState::Waiting || next.delayed {
        return (Some(next), OutboxCommand::None);
    }
    next.delayed = true;
    (Some(next), OutboxCommand::Persist)
}

fn step_undo(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    match next.state {
        OutboxState::Waiting => (None, OutboxCommand::CancelToDraft { notice: None }),
        OutboxState::Sending => {
            if next.undo_requested {
                (Some(next), OutboxCommand::None)
            } else {
                next.undo_requested = true;
                (Some(next), OutboxCommand::Persist)
            }
        }
        OutboxState::Sent => match next.sent_message_id {
            Some(message_id) => (None, OutboxCommand::TrashSentAndDelete { message_id }),
            None => (None, OutboxCommand::DeleteRowAndUndo),
        },
    }
}

fn step_toast_closed(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state == OutboxState::Sent {
        return (None, OutboxCommand::DeleteRowAndUndo);
    }
    if next.toast_closed {
        return (Some(next), OutboxCommand::None);
    }
    next.toast_closed = true;
    (Some(next), OutboxCommand::Persist)
}

fn step_draft_write_failed(
    mut next: OutboxSnapshot,
    transient: bool,
    message: String,
) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if !matches!(next.state, OutboxState::Sending | OutboxState::Waiting) {
        return (Some(next), OutboxCommand::None);
    }
    if !transient {
        return (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Failed(message)),
            },
        );
    }
    if next.undo_requested {
        return (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            },
        );
    }
    next.state = OutboxState::Waiting;
    next.delayed = true;
    (Some(next), OutboxCommand::Persist)
}

fn step_auth_failed(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state == OutboxState::Sent {
        return (Some(next), OutboxCommand::None);
    }
    if next.undo_requested {
        return (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            },
        );
    }
    if next.state == OutboxState::Sending {
        next.state = OutboxState::Waiting;
        next.delayed = true;
        (Some(next), OutboxCommand::Persist)
    } else if next.state == OutboxState::Waiting && !next.delayed {
        next.delayed = true;
        (Some(next), OutboxCommand::Persist)
    } else {
        (Some(next), OutboxCommand::None)
    }
}

fn step_send_succeeded(
    mut next: OutboxSnapshot,
    message_id: GmailMessageId,
    thread_id: GmailThreadId,
) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.undo_requested {
        return (None, OutboxCommand::TrashSentAndDelete { message_id });
    }
    if next.toast_closed {
        return (None, OutboxCommand::FetchSentThread { thread_id });
    }
    next.state = OutboxState::Sent;
    next.delayed = false;
    next.sent_message_id = Some(message_id);
    (Some(next), OutboxCommand::FetchSentThread { thread_id })
}

fn step_probe_present(next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state != OutboxState::Sending {
        return (Some(next), OutboxCommand::None);
    }
    if next.undo_requested {
        return (
            None,
            OutboxCommand::CancelToDraft {
                notice: Some(OutboxNotice::Undone),
            },
        );
    }
    (Some(next), OutboxCommand::RetrySend)
}

fn step_probe_missing(mut next: OutboxSnapshot) -> (Option<OutboxSnapshot>, OutboxCommand) {
    if next.state != OutboxState::Sending {
        return (Some(next), OutboxCommand::None);
    }
    if next.toast_closed || next.undo_requested {
        return (None, OutboxCommand::DeleteRowAndUndo);
    }
    next.state = OutboxState::Sent;
    next.delayed = false;
    next.sent_message_id = None;
    (Some(next), OutboxCommand::Persist)
}
