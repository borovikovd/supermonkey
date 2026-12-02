use serde::{Deserialize, Serialize};

use super::accounts::ACCOUNT_GONE;
use super::mailbox::{Mailbox, Verdict, refuse};
use super::triage::ThreadChange;
use super::vocabulary::{AccountId, OutboxId, PinKind, SplitId, UndoEntryId};
use super::{sending, splits, triage};

pub const UNDO_GONE: &str = "That change can no longer be undone";

pub fn undo(mail: &mut dyn Mailbox, account: AccountId, entry: UndoEntryId) -> Verdict {
    if !mail.has_account(account)? {
        return refuse(ACCOUNT_GONE);
    }
    let Some(action) = mail.take_undo(account, entry)? else {
        return refuse(UNDO_GONE);
    };
    match action {
        UndoAction::Mail { threads } => triage::revert(mail, account, threads),
        UndoAction::Send { outbox } => sending::undo_send(mail, outbox),
        UndoAction::Pin {
            pin_kind,
            value,
            previous,
        } => splits::undo_pin(mail, account, pin_kind, &value, previous),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UndoAction {
    Mail {
        threads: Vec<ThreadChange>,
    },
    Send {
        outbox: OutboxId,
    },
    Pin {
        pin_kind: PinKind,
        value: String,
        previous: Option<SplitId>,
    },
}
