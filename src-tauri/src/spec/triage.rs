use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::accounts::ACCOUNT_GONE;
use super::contract::{ModifyAction, SnoozeChange};
use super::mail::{MessageFacts, Thread, ThreadState};
use super::mailbox::{GmailChange, Mailbox, Verdict, refuse};
use super::undo::UndoAction;
use super::vocabulary::{
    AccountId, GmailMessageId, LabelId, LabelSet, MessageId, Millis, ModifyKind, SystemLabel,
    ThreadId,
};

pub fn change(mail: &mut dyn Mailbox, ask: ModifyAction) -> Verdict {
    if !mail.has_account(ask.account)? {
        return refuse(ACCOUNT_GONE);
    }
    let delta = match LabelDelta::new(ask.add, ask.remove) {
        Ok(delta) => delta,
        Err(err) => return refuse(err.to_string()),
    };
    let snooze_edit = ask.snooze.map(|s| match s {
        SnoozeChange::Set(at) => SnoozeEdit::Set(at),
        SnoozeChange::Clear => SnoozeEdit::Clear,
    });
    let mut undoable = Vec::new();
    for id in ask.threads {
        let Some(now) = mail.thread(ask.account, id)? else {
            continue;
        };
        let change = plan_modify(
            ThreadModify {
                thread_id: id,
                thread: &now.thread,
                kind: ask.kind,
                snooze_before: now.snoozed_until,
                snooze_edit,
            },
            &delta,
        );
        if change.is_noop() {
            continue;
        }
        let gmail = GmailChange {
            messages: &sent_to_gmail(&now.thread, &change, &delta),
            add: delta.add(),
            remove: delta.remove(),
        };
        mail.change_thread(ask.account, &now, &change, gmail)?;
        if ask.undoable {
            undoable.push(change);
        }
    }
    if undoable.is_empty() {
        return Ok(());
    }
    mail.offer_undo(ask.account, &UndoAction::Mail { threads: undoable })
}

pub fn revert(mail: &mut dyn Mailbox, account: AccountId, changes: Vec<ThreadChange>) -> Verdict {
    for change in changes {
        let Some(now) = mail.thread(account, change.thread)? else {
            continue;
        };
        let back = change.undone(&now);
        mail.revert_thread(account, &now, &back)?;
    }
    Ok(())
}

#[must_use]
pub fn sent_to_gmail(
    thread: &Thread,
    change: &ThreadChange,
    delta: &LabelDelta,
) -> Vec<GmailMessageId> {
    let changed = || change.messages.iter().map(|m| m.gmail_id.clone()).collect();
    if change.messages.is_empty() || delta.adds_unread_only() {
        return changed();
    }
    let leaves_trash = delta
        .remove()
        .iter()
        .any(|l| l.as_str() == SystemLabel::Trash.id() || l.as_str() == SystemLabel::Spam.id());
    let scope: Vec<GmailMessageId> = thread
        .messages()
        .iter()
        .filter(|m| !m.is_draft && (leaves_trash || m.is_live()))
        .map(|m| m.gmail_id.clone())
        .collect();
    if scope.is_empty() { changed() } else { scope }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ModifyError {
    #[error("UNREAD can't be mixed with other label changes")]
    UnreadMixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDelta {
    add: Vec<LabelId>,
    remove: Vec<LabelId>,
}

impl LabelDelta {
    pub fn new(add: Vec<LabelId>, remove: Vec<LabelId>) -> Result<Self, ModifyError> {
        let adds_unread = add.iter().any(|l| l.0 == SystemLabel::Unread.id());
        let has_other = add
            .iter()
            .chain(&remove)
            .any(|l| l.0 != SystemLabel::Unread.id());
        if adds_unread && has_other {
            return Err(ModifyError::UnreadMixed);
        }
        Ok(Self { add, remove })
    }

    #[must_use]
    pub fn add(&self) -> &[LabelId] {
        &self.add
    }

    #[must_use]
    pub fn remove(&self) -> &[LabelId] {
        &self.remove
    }

    #[must_use]
    pub fn adds_unread_only(&self) -> bool {
        self.remove.is_empty()
            && !self.add.is_empty()
            && self.add.iter().all(|l| l.0 == SystemLabel::Unread.id())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageChange {
    pub message: MessageId,
    pub gmail_id: GmailMessageId,
    pub added: Vec<LabelId>,
    pub removed: Vec<LabelId>,
}

impl MessageChange {
    #[must_use]
    pub fn apply(&self, current: &LabelSet) -> LabelSet {
        current.clone().without(&self.removed).and(&self.added)
    }

    #[must_use]
    pub fn reverted(self, current: &LabelSet) -> Option<Self> {
        let added: Vec<LabelId> = self
            .removed
            .into_iter()
            .filter(|l| !current.contains(l.as_str()))
            .collect();
        let removed: Vec<LabelId> = self
            .added
            .into_iter()
            .filter(|l| current.contains(l.as_str()))
            .collect();
        if added.is_empty() && removed.is_empty() {
            return None;
        }
        Some(Self {
            message: self.message,
            gmail_id: self.gmail_id,
            added,
            removed,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnoozeEdit {
    Set(Millis),
    Clear,
}

#[must_use]
pub const fn snooze_after(
    kind: ModifyKind,
    current: Option<Millis>,
    edit: Option<SnoozeEdit>,
) -> Option<Millis> {
    match edit {
        Some(SnoozeEdit::Set(at)) => Some(at),
        Some(SnoozeEdit::Clear) => None,
        None => match kind {
            ModifyKind::Done | ModifyKind::ReturnToInbox | ModifyKind::Trash | ModifyKind::Spam => {
                None
            }
            ModifyKind::Snooze
            | ModifyKind::Star
            | ModifyKind::Unstar
            | ModifyKind::Read
            | ModifyKind::Unread
            | ModifyKind::Label
            | ModifyKind::RemoveLabel => current,
        },
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThreadModify<'a> {
    pub thread_id: ThreadId,
    pub thread: &'a Thread,
    pub kind: ModifyKind,
    pub snooze_before: Option<Millis>,
    pub snooze_edit: Option<SnoozeEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadChange {
    pub thread: ThreadId,
    pub messages: Vec<MessageChange>,
    pub snooze_before: Option<Millis>,
    pub snooze_after: Option<Millis>,
}

impl ThreadChange {
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.messages.is_empty() && self.snooze_before == self.snooze_after
    }

    #[must_use]
    pub fn restores_snooze(&self) -> bool {
        self.snooze_before.is_some() && self.snooze_before != self.snooze_after
    }

    #[must_use]
    pub fn snooze_undone(&self, current: Option<Millis>) -> Option<Millis> {
        if self.snooze_before != self.snooze_after && current == self.snooze_after {
            self.snooze_before
        } else {
            current
        }
    }

    #[must_use]
    pub fn undone(self, now: &ThreadState) -> Self {
        let snooze_after = self.snooze_undone(now.snoozed_until);
        let messages = self
            .messages
            .into_iter()
            .filter_map(|change| {
                let message = now
                    .thread
                    .messages()
                    .iter()
                    .find(|m| m.id == change.message)?;
                let mut back = change.reverted(&message.labels)?;
                back.added.sort_by(|a, b| a.0.cmp(&b.0));
                back.removed.sort_by(|a, b| a.0.cmp(&b.0));
                Some(back)
            })
            .collect();
        Self {
            thread: self.thread,
            messages,
            snooze_before: now.snoozed_until,
            snooze_after,
        }
    }
}

#[must_use]
pub fn plan_modify(input: ThreadModify<'_>, delta: &LabelDelta) -> ThreadChange {
    let snooze_next = snooze_after(input.kind, input.snooze_before, input.snooze_edit);
    let mut messages = Vec::new();

    if delta.adds_unread_only() {
        if let Some(target) = input.thread.latest_live() {
            push_change(&mut messages, target, delta);
        }
    } else {
        for msg in input.thread.messages().iter().filter(|m| !m.is_draft) {
            push_change(&mut messages, msg, delta);
        }
    }

    ThreadChange {
        thread: input.thread_id,
        messages,
        snooze_before: input.snooze_before,
        snooze_after: snooze_next,
    }
}

fn push_change(out: &mut Vec<MessageChange>, msg: &MessageFacts, delta: &LabelDelta) {
    let added: Vec<LabelId> = delta
        .add()
        .iter()
        .filter(|l| !msg.labels.contains(l.as_str()))
        .cloned()
        .collect();
    let removed: Vec<LabelId> = delta
        .remove()
        .iter()
        .filter(|l| msg.labels.contains(l.as_str()))
        .cloned()
        .collect();
    if !added.is_empty() || !removed.is_empty() {
        out.push(MessageChange {
            message: msg.id,
            gmail_id: msg.gmail_id.clone(),
            added,
            removed,
        });
    }
}
