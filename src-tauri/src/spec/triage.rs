use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::accounts::ACCOUNT_GONE;
use super::contract::{Intent, Triage};
use super::mail::{MessageFacts, Thread, ThreadState};
use super::mailbox::{GmailChange, IfRefused, Mailbox, Verdict, refuse};
use super::undo::UndoAction;
use super::vocabulary::SystemLabel::{Inbox, Spam, Starred, Trash, Unread};
use super::vocabulary::{
    AccountId, GmailMessageId, LabelId, LabelSet, MessageId, Millis, NoticeKind, ThreadId,
};

pub const NOT_SAVED: &str = "Couldn't save that change to Gmail";

impl Intent {
    #[must_use]
    pub fn edit(&self) -> Edit {
        match self {
            Self::Done => remove([Inbox, Unread]).unsnooze(),
            Self::ReturnToInbox => add([Inbox]).remove([Trash, Spam]).unsnooze(),
            Self::Trash => add([Trash]).remove([Inbox, Spam]).unsnooze(),
            Self::Spam => add([Spam]).remove([Inbox, Trash]).unsnooze(),
            Self::Snooze { until } => remove([Inbox]).snooze_until(*until),
            Self::Star => add([Starred]),
            Self::Unstar => remove([Starred]),
            Self::Read | Self::Seen => remove([Unread]),
            Self::Unread => add([Unread]).on_latest_message(),
            Self::Label { label } => add([label.clone()]),
            Self::RemoveLabel { label } => remove([label.clone()]),
        }
    }

    #[must_use]
    pub const fn undoable(&self) -> bool {
        !matches!(self, Self::Seen)
    }
}

#[must_use]
pub fn waking() -> Edit {
    add([Inbox]).on_live_messages().unsnooze()
}

pub fn change(mail: &mut dyn Mailbox, ask: Triage) -> Verdict {
    if !mail.has_account(ask.account)? {
        return refuse(ACCOUNT_GONE);
    }
    let edit = ask.intent.edit();
    let mut changed = Vec::new();
    for id in ask.threads {
        let Some(now) = mail.thread(ask.account, id)? else {
            continue;
        };
        let change = edit.on(&now);
        if change.is_noop() {
            continue;
        }
        let gmail = GmailChange {
            messages: &sent_to_gmail(&now.thread, &change, &edit),
            add: edit.adds(),
            remove: edit.removes(),
            if_refused: IfRefused::Revert,
        };
        mail.change_thread(ask.account, &now, &change, gmail)?;
        changed.push(change);
    }
    if changed.is_empty() || !ask.intent.undoable() {
        return Ok(());
    }
    mail.offer_undo(ask.account, &UndoAction::Mail { threads: changed })
}

pub fn revert(mail: &mut dyn Mailbox, account: AccountId, changes: Vec<ThreadChange>) -> Verdict {
    for change in changes {
        let Some(now) = mail.thread(account, change.thread)? else {
            continue;
        };
        let back = change.undone(&now);
        let groups = back.by_label_change();
        let gmail: Vec<GmailChange<'_>> = groups
            .iter()
            .map(|((add, remove), messages)| GmailChange {
                messages,
                add,
                remove,
                if_refused: IfRefused::Revert,
            })
            .collect();
        mail.revert_thread(account, &now, &back, &gmail)?;
    }
    Ok(())
}

pub fn wake(mail: &mut dyn Mailbox, account: AccountId, id: ThreadId) -> Verdict {
    let Some(now) = mail.thread(account, id)? else {
        return Ok(());
    };
    let edit = waking();
    let change = edit.on(&now);
    let gmail = GmailChange {
        messages: &sent_to_gmail(&now.thread, &change, &edit),
        add: edit.adds(),
        remove: edit.removes(),
        if_refused: IfRefused::Keep,
    };
    mail.change_thread(account, &now, &change, gmail)
}

pub fn refused_by_gmail(
    mail: &mut dyn Mailbox,
    account: AccountId,
    change: ThreadChange,
    reason: &str,
) -> Verdict {
    let thread = change.thread;
    if let Some(now) = mail.thread(account, thread)? {
        let back = change.undone(&now);
        mail.revert_thread(account, &now, &back, &[])?;
    }
    let message = format!("{NOT_SAVED}: {reason}");
    mail.notice(account, NoticeKind::Rejected, thread, &message)
}

#[must_use]
pub fn sent_to_gmail(thread: &Thread, change: &ThreadChange, edit: &Edit) -> Vec<GmailMessageId> {
    let changed = || change.messages.iter().map(|m| m.gmail_id.clone()).collect();
    if change.messages.is_empty() || edit.scope != Scope::WholeThread {
        return changed();
    }
    let leaves_trash = edit
        .remove
        .iter()
        .any(|l| l.as_str() == Trash.id() || l.as_str() == Spam.id());
    let scope: Vec<GmailMessageId> = thread
        .messages()
        .iter()
        .filter(|m| !m.is_draft && (leaves_trash || m.is_live()))
        .map(|m| m.gmail_id.clone())
        .collect();
    if scope.is_empty() { changed() } else { scope }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    WholeThread,
    LatestMessage,
    LiveMessages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnoozeEdit {
    Set(Millis),
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    add: Vec<LabelId>,
    remove: Vec<LabelId>,
    snooze: Option<SnoozeEdit>,
    scope: Scope,
}

fn add<L: Into<LabelId>>(labels: impl IntoIterator<Item = L>) -> Edit {
    Edit {
        add: labels.into_iter().map(Into::into).collect(),
        remove: Vec::new(),
        snooze: None,
        scope: Scope::WholeThread,
    }
}

fn remove<L: Into<LabelId>>(labels: impl IntoIterator<Item = L>) -> Edit {
    add::<LabelId>([]).remove(labels)
}

impl Edit {
    #[must_use]
    fn remove<L: Into<LabelId>>(mut self, labels: impl IntoIterator<Item = L>) -> Self {
        self.remove = labels.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    const fn unsnooze(mut self) -> Self {
        self.snooze = Some(SnoozeEdit::Clear);
        self
    }

    #[must_use]
    const fn snooze_until(mut self, at: Millis) -> Self {
        self.snooze = Some(SnoozeEdit::Set(at));
        self
    }

    #[must_use]
    const fn on_latest_message(mut self) -> Self {
        self.scope = Scope::LatestMessage;
        self
    }

    #[must_use]
    const fn on_live_messages(mut self) -> Self {
        self.scope = Scope::LiveMessages;
        self
    }

    #[must_use]
    pub fn adds(&self) -> &[LabelId] {
        &self.add
    }

    #[must_use]
    pub fn removes(&self) -> &[LabelId] {
        &self.remove
    }

    #[must_use]
    pub const fn snooze(&self) -> Option<SnoozeEdit> {
        self.snooze
    }

    #[must_use]
    pub const fn scope(&self) -> Scope {
        self.scope
    }

    #[must_use]
    pub fn on(&self, now: &ThreadState) -> ThreadChange {
        let thread = &now.thread;
        let messages = match self.scope {
            Scope::LatestMessage => thread
                .latest_live()
                .into_iter()
                .filter_map(|m| self.on_message(m))
                .collect(),
            Scope::LiveMessages => thread
                .messages()
                .iter()
                .filter(|m| m.is_live())
                .filter_map(|m| self.on_message(m))
                .collect(),
            Scope::WholeThread => thread
                .messages()
                .iter()
                .filter(|m| !m.is_draft)
                .filter_map(|m| self.on_message(m))
                .collect(),
        };
        ThreadChange {
            thread: now.id,
            messages,
            snooze_before: now.snoozed_until,
            snooze_after: match self.snooze {
                Some(SnoozeEdit::Set(at)) => Some(at),
                Some(SnoozeEdit::Clear) => None,
                None => now.snoozed_until,
            },
        }
    }

    fn on_message(&self, msg: &MessageFacts) -> Option<MessageChange> {
        let added: Vec<LabelId> = self
            .add
            .iter()
            .filter(|l| !msg.labels.contains(l.as_str()))
            .cloned()
            .collect();
        let removed: Vec<LabelId> = self
            .remove
            .iter()
            .filter(|l| msg.labels.contains(l.as_str()))
            .cloned()
            .collect();
        (!added.is_empty() || !removed.is_empty()).then(|| MessageChange {
            message: msg.id,
            gmail_id: msg.gmail_id.clone(),
            added,
            removed,
        })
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
    pub fn by_label_change(&self) -> BTreeMap<(&[LabelId], &[LabelId]), Vec<GmailMessageId>> {
        let mut groups: BTreeMap<(&[LabelId], &[LabelId]), Vec<GmailMessageId>> = BTreeMap::new();
        for message in &self.messages {
            groups
                .entry((message.added.as_slice(), message.removed.as_slice()))
                .or_default()
                .push(message.gmail_id.clone());
        }
        groups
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
