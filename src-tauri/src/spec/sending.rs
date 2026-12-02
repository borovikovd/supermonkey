use super::mailbox::{Mailbox, Verdict, refuse};
use super::outbox::{OutboxCommand, OutboxEvent, OutboxSnapshot, step};
use super::undo::{UNDO_GONE, UndoAction};
use super::vocabulary::{DraftId, DraftRecord, OutboxId, is_valid_email};

pub const UNDO_WINDOW_MS: i64 = 10_000;

pub const DRAFT_GONE: &str = "That draft is gone";
pub const ALREADY_SENDING: &str = "That draft is already sending";
pub const NO_RECIPIENT: &str = "Add a recipient";

pub fn send(mail: &mut dyn Mailbox, id: &DraftId) -> Verdict {
    let Some(draft) = mail.draft(id)? else {
        return refuse(DRAFT_GONE);
    };
    if draft.in_outbox {
        return refuse(ALREADY_SENDING);
    }
    sendable(&draft)?;
    let account = draft.account;
    let sending = mail.send_later(draft, UNDO_WINDOW_MS)?;
    mail.offer_undo(account, &UndoAction::Send { outbox: sending })
}

pub fn sendable(draft: &DraftRecord) -> Verdict {
    let recipients = || draft.to.iter().chain(&draft.cc).chain(&draft.bcc);
    if recipients().next().is_none() {
        return refuse(NO_RECIPIENT);
    }
    let invalid: Vec<&str> = recipients()
        .filter(|addr| !is_valid_email(&addr.email))
        .map(|addr| addr.email.as_str())
        .collect();
    if let [only] = invalid.as_slice() {
        return refuse(not_an_address(only));
    }
    if !invalid.is_empty() {
        return refuse(format!("Fix these addresses: {}", invalid.join(", ")));
    }
    if let Some(from) = &draft.from
        && !is_valid_email(&from.email)
    {
        return refuse(not_an_address(&from.email));
    }
    Ok(())
}

fn not_an_address(email: &str) -> String {
    format!("Not sent: {email} isn't a valid email address")
}

pub fn undo_send(mail: &mut dyn Mailbox, id: OutboxId) -> Verdict {
    let Some(mut sending) = mail.sending(id)? else {
        return refuse(UNDO_GONE);
    };
    let (next, command) = step(OutboxSnapshot::of(&sending), OutboxEvent::UndoRequested);
    match command {
        OutboxCommand::CancelToDraft { .. } => mail.return_to_drafts(&sending),
        OutboxCommand::Persist => {
            let Some(next) = next else {
                return Ok(());
            };
            next.write_to(&mut sending);
            mail.request_undo(&sending)
        }
        OutboxCommand::TrashSentAndDelete { message_id } => {
            mail.trash_sent_copy(&sending, &message_id)
        }
        OutboxCommand::DeleteRowAndUndo => mail.forget_sending(&sending),
        OutboxCommand::None | OutboxCommand::FetchSentThread { .. } | OutboxCommand::RetrySend => {
            Ok(())
        }
    }
}

pub fn close_toast(mail: &mut dyn Mailbox, id: OutboxId) -> Verdict {
    let Some(mut sending) = mail.sending(id)? else {
        return Ok(());
    };
    let (next, command) = step(OutboxSnapshot::of(&sending), OutboxEvent::ToastClosed);
    match command {
        OutboxCommand::DeleteRowAndUndo => {
            mail.end_undo_of(&sending)?;
            if sending.thread.is_some() && !mail.sent_copy_arrived(&sending)? {
                sending.toast_closed = true;
                mail.save_sending(&sending)
            } else {
                mail.forget_sending(&sending)
            }
        }
        OutboxCommand::Persist => {
            let Some(next) = next else {
                return Ok(());
            };
            next.write_to(&mut sending);
            mail.save_sending(&sending)
        }
        OutboxCommand::None
        | OutboxCommand::CancelToDraft { .. }
        | OutboxCommand::TrashSentAndDelete { .. }
        | OutboxCommand::FetchSentThread { .. }
        | OutboxCommand::RetrySend => Ok(()),
    }
}
