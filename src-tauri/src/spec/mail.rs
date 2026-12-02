use super::vocabulary::{
    Addr, GmailMessageId, Identity, LabelSet, MessageId, Millis, SystemLabel, ThreadId,
};

#[must_use]
pub fn is_live(is_draft: bool, labels: &LabelSet) -> bool {
    !is_draft && !labels.has(SystemLabel::Trash) && !labels.has(SystemLabel::Spam)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFacts {
    pub id: MessageId,
    pub gmail_id: GmailMessageId,
    pub date: Millis,
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    pub subject: String,
    pub snippet: String,
    pub message_id_hdr: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub is_list: bool,
    pub is_draft: bool,
    pub has_attachments: bool,
    pub labels: LabelSet,
}

impl MessageFacts {
    #[must_use]
    pub fn has(&self, label: SystemLabel) -> bool {
        self.labels.has(label)
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        is_live(self.is_draft, &self.labels)
    }

    #[must_use]
    pub fn sender_display(&self) -> &str {
        self.from.display_name()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread(Vec<MessageFacts>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDigest<'a> {
    pub latest: &'a MessageFacts,
    pub subject: &'a str,
    pub snippet: &'a str,
    pub sender: &'a str,
    pub sender_email: &'a str,
    pub sort_time: Millis,
    pub message_count: u32,
    pub unread: bool,
    pub has_attachments: bool,
    pub has_live: bool,
    pub labels: LabelSet,
}

impl ThreadDigest<'_> {
    #[must_use]
    pub fn in_inbox(&self) -> bool {
        self.has_live && self.labels.has(SystemLabel::Inbox)
    }

    #[must_use]
    pub fn in_trash(&self) -> bool {
        self.labels.has(SystemLabel::Trash)
    }

    #[must_use]
    pub fn in_spam(&self) -> bool {
        self.labels.has(SystemLabel::Spam)
    }
}

impl Thread {
    #[must_use]
    pub fn new(mut messages: Vec<MessageFacts>) -> Self {
        messages.sort_by_key(|m| (m.date, m.id));
        Self(messages)
    }

    #[must_use]
    pub fn messages(&self) -> &[MessageFacts] {
        &self.0
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn latest_live(&self) -> Option<&MessageFacts> {
        self.0.iter().rev().find(|m| m.is_live())
    }

    #[must_use]
    pub fn latest_non_draft(&self) -> Option<&MessageFacts> {
        self.0.iter().rev().find(|m| !m.is_draft)
    }

    #[must_use]
    pub fn latest(&self) -> Option<&MessageFacts> {
        self.latest_live()
            .or_else(|| self.latest_non_draft())
            .or_else(|| self.0.last())
    }

    #[must_use]
    pub fn latest_from_someone_else(&self, identity: &Identity) -> Option<&MessageFacts> {
        self.0
            .iter()
            .rev()
            .find(|m| m.is_live() && !identity.is_mine(&m.from.email))
            .or_else(|| self.latest_live())
    }

    #[must_use]
    pub fn labels(&self) -> LabelSet {
        let mut out = LabelSet::new();
        for msg in &self.0 {
            if msg.is_live() {
                for label in &msg.labels {
                    if label.0 != SystemLabel::Draft.id() {
                        out.insert(label.clone());
                    }
                }
            } else if !msg.is_draft {
                if msg.has(SystemLabel::Trash) {
                    out.insert(SystemLabel::Trash.label_id());
                }
                if msg.has(SystemLabel::Spam) {
                    out.insert(SystemLabel::Spam.label_id());
                }
            }
        }
        out
    }

    #[must_use]
    pub fn digest(&self) -> Option<ThreadDigest<'_>> {
        let latest = self.latest()?;
        let live: Vec<&MessageFacts> = self.0.iter().filter(|m| m.is_live()).collect();
        let has_live = !live.is_empty();
        let non_drafts: Vec<&MessageFacts> = self.0.iter().filter(|m| !m.is_draft).collect();
        let counted = if has_live { &live } else { &non_drafts };
        let message_count = u32::try_from(counted.len()).unwrap_or(u32::MAX);
        let unread = counted.iter().any(|m| m.has(SystemLabel::Unread));
        let has_attachments = counted.iter().any(|m| m.has_attachments);
        let labels = self.labels();
        let subject = counted
            .iter()
            .find(|m| !m.subject.is_empty())
            .map_or(latest.subject.as_str(), |m| m.subject.as_str());
        Some(ThreadDigest {
            latest,
            subject,
            snippet: &latest.snippet,
            sender: latest.sender_display(),
            sender_email: &latest.from.email,
            sort_time: latest.date,
            message_count,
            unread,
            has_attachments,
            has_live,
            labels,
        })
    }

    fn has_inbox(&self) -> bool {
        self.0
            .iter()
            .any(|m| m.is_live() && m.has(SystemLabel::Inbox))
    }

    #[must_use]
    pub fn gained_inbox(before: Option<&Self>, after: &Self, identity: &Identity) -> bool {
        let had_inbox = before.is_some_and(Self::has_inbox);
        let now_inbox = after.has_inbox();
        if !now_inbox {
            return false;
        }
        if !had_inbox {
            let new_external = after.0.iter().any(|m| {
                m.is_live()
                    && m.has(SystemLabel::Inbox)
                    && !identity.is_mine(&m.from.email)
                    && before.is_none_or(|b| {
                        !b.0.iter()
                            .any(|old| old.gmail_id == m.gmail_id && old.has(SystemLabel::Inbox))
                    })
            });
            let existing_gained_inbox = before.is_some_and(|b| {
                after.0.iter().any(|m| {
                    m.is_live()
                        && m.has(SystemLabel::Inbox)
                        && b.0
                            .iter()
                            .any(|old| old.gmail_id == m.gmail_id && !old.has(SystemLabel::Inbox))
                })
            });
            return new_external || existing_gained_inbox;
        }
        after.0.iter().any(|m| {
            m.is_live()
                && m.has(SystemLabel::Inbox)
                && !identity.is_mine(&m.from.email)
                && before.is_none_or(|b| !b.0.iter().any(|old| old.gmail_id == m.gmail_id))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadState {
    pub id: ThreadId,
    pub thread: Thread,
    pub snoozed_until: Option<Millis>,
}
