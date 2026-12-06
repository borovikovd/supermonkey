use serde::{Deserialize, Serialize};

use super::{
    GmailMessageId, LabelId, LabelSet, MessageId, Millis, SystemLabel, Thread, ThreadId, View,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadAction {
    MarkDone,
    ReturnToInbox,
    Trash,
    Spam,
    Snooze(Millis),
    MarkRead,
    MarkReadOnOpen,
    MarkUnread,
    Star,
    Unstar,
    AddLabel(LabelId),
    RemoveLabel(LabelId),
    RemoveFromView(View),
}

impl ThreadAction {
    #[must_use]
    pub const fn is_undoable(&self) -> bool {
        !matches!(self, Self::MarkReadOnOpen)
    }

    const fn snooze_after(&self, before: Option<Millis>) -> Option<Millis> {
        match self {
            Self::MarkDone | Self::ReturnToInbox | Self::Trash | Self::Spam => None,
            Self::Snooze(until) => Some(*until),
            Self::MarkRead
            | Self::MarkReadOnOpen
            | Self::MarkUnread
            | Self::Star
            | Self::Unstar
            | Self::AddLabel(_)
            | Self::RemoveLabel(_)
            | Self::RemoveFromView(_) => before,
        }
    }

    fn label_delta(&self, thread: &Thread) -> (Vec<LabelId>, Vec<LabelId>) {
        let lbl = SystemLabel::label_id;
        match self {
            Self::MarkDone => (
                Vec::new(),
                vec![lbl(SystemLabel::Inbox), lbl(SystemLabel::Unread)],
            ),
            Self::ReturnToInbox => (
                vec![lbl(SystemLabel::Inbox)],
                return_to_inbox_removals(thread),
            ),
            Self::Trash => (
                vec![lbl(SystemLabel::Trash)],
                vec![lbl(SystemLabel::Inbox), lbl(SystemLabel::Spam)],
            ),
            Self::Spam => (
                vec![lbl(SystemLabel::Spam)],
                vec![lbl(SystemLabel::Inbox), lbl(SystemLabel::Trash)],
            ),
            Self::Snooze(_) => (Vec::new(), vec![lbl(SystemLabel::Inbox)]),
            Self::MarkRead | Self::MarkReadOnOpen => (Vec::new(), vec![lbl(SystemLabel::Unread)]),
            Self::MarkUnread => (vec![lbl(SystemLabel::Unread)], Vec::new()),
            Self::Star => (vec![lbl(SystemLabel::Starred)], Vec::new()),
            Self::Unstar => (Vec::new(), vec![lbl(SystemLabel::Starred)]),
            Self::AddLabel(label) => (vec![label.clone()], Vec::new()),
            Self::RemoveLabel(label) => (Vec::new(), vec![label.clone()]),
            Self::RemoveFromView(view) => {
                (Vec::new(), view.removable_label().into_iter().collect())
            }
        }
    }

    #[must_use]
    pub fn plan(
        &self,
        thread_id: ThreadId,
        thread: &Thread,
        snooze_before: Option<Millis>,
    ) -> PlannedAction {
        let (add, remove) = self.label_delta(thread);
        let snooze_after = self.snooze_after(snooze_before);
        let latest_only = matches!(self, Self::MarkUnread);

        let mut messages = Vec::new();
        if latest_only {
            if let Some(target) = thread.latest_live() {
                push_change(&mut messages, target, &add, &remove);
            }
        } else {
            for msg in thread.messages().iter().filter(|m| !m.is_draft) {
                push_change(&mut messages, msg, &add, &remove);
            }
        }

        let includes_trashed = remove
            .iter()
            .any(|l| l.as_str() == SystemLabel::Trash.id() || l.as_str() == SystemLabel::Spam.id());

        PlannedAction {
            change: ThreadChange {
                thread: thread_id,
                messages,
                snooze_before,
                snooze_after,
            },
            add,
            remove,
            includes_trashed,
            latest_only,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAction {
    pub change: ThreadChange,
    pub add: Vec<LabelId>,
    pub remove: Vec<LabelId>,
    pub includes_trashed: bool,
    pub latest_only: bool,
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
}

fn return_to_inbox_removals(thread: &Thread) -> Vec<LabelId> {
    let mut in_trash = false;
    let mut in_spam = false;
    for msg in thread.messages() {
        if msg.is_draft {
            continue;
        }
        in_trash |= msg.has(SystemLabel::Trash);
        in_spam |= msg.has(SystemLabel::Spam);
    }
    let mut remove = Vec::new();
    if in_trash {
        remove.push(SystemLabel::Trash.label_id());
    }
    if in_spam {
        remove.push(SystemLabel::Spam.label_id());
    }
    remove
}

fn push_change(
    out: &mut Vec<MessageChange>,
    msg: &super::MessageFacts,
    add: &[LabelId],
    remove: &[LabelId],
) {
    let added: Vec<LabelId> = add
        .iter()
        .filter(|l| !msg.labels.contains(l.as_str()))
        .cloned()
        .collect();
    let removed: Vec<LabelId> = remove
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
