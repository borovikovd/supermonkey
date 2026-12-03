use super::mail::ThreadDigest;
use super::triage::{Edit, Scope, SnoozeEdit};
use super::vocabulary::{LabelId, SystemLabel, View};

impl View {
    #[must_use]
    pub fn listing(&self) -> Option<Listing> {
        Some(match self {
            Self::Inbox => threads().in_inbox().by_split(),
            Self::Done => threads().live().not_in_inbox().not_snoozed(),
            Self::AllMail => threads().live(),
            Self::Snoozed => threads().live().not_in_inbox().snoozed().soonest_first(),
            Self::Starred => threads().live().labelled(SystemLabel::Starred.label_id()),
            Self::Sent => threads().live().labelled(SystemLabel::Sent.label_id()),
            Self::Trash => threads().labelled(SystemLabel::Trash.label_id()),
            Self::Spam => threads().labelled(SystemLabel::Spam.label_id()),
            Self::Label { label } => threads().live().labelled(label.clone()),
            Self::Drafts => return None,
        })
    }

    #[must_use]
    pub fn lists(&self, digest: &ThreadDigest<'_>, snoozed: bool) -> bool {
        self.listing().is_some_and(|l| l.admits(digest, snoozed))
    }

    #[must_use]
    pub fn loses(&self, edit: &Edit) -> bool {
        self.listing().is_some_and(|l| l.loses(edit))
    }

    #[must_use]
    pub fn label(&self) -> Option<LabelId> {
        self.listing().and_then(|l| l.required_label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    NewestFirst,
    BySplitThenNewest,
    SoonestWakeFirst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    live: bool,
    in_inbox: Option<bool>,
    snoozed: Option<bool>,
    label: Option<LabelId>,
    order: Order,
}

#[must_use]
pub const fn threads() -> Listing {
    Listing {
        live: false,
        in_inbox: None,
        snoozed: None,
        label: None,
        order: Order::NewestFirst,
    }
}

impl Listing {
    #[must_use]
    pub const fn live(mut self) -> Self {
        self.live = true;
        self
    }

    #[must_use]
    pub const fn in_inbox(mut self) -> Self {
        self.in_inbox = Some(true);
        self
    }

    #[must_use]
    pub const fn not_in_inbox(mut self) -> Self {
        self.in_inbox = Some(false);
        self
    }

    #[must_use]
    pub const fn snoozed(mut self) -> Self {
        self.snoozed = Some(true);
        self
    }

    #[must_use]
    pub const fn not_snoozed(mut self) -> Self {
        self.snoozed = Some(false);
        self
    }

    #[must_use]
    pub fn labelled(mut self, label: LabelId) -> Self {
        self.label = Some(label);
        self
    }

    #[must_use]
    pub const fn by_split(mut self) -> Self {
        self.order = Order::BySplitThenNewest;
        self
    }

    #[must_use]
    pub const fn soonest_first(mut self) -> Self {
        self.order = Order::SoonestWakeFirst;
        self
    }

    #[must_use]
    pub const fn order(&self) -> Order {
        self.order
    }

    #[must_use]
    pub fn admits(&self, digest: &ThreadDigest<'_>, snoozed: bool) -> bool {
        (!self.live || digest.has_live)
            && self.in_inbox.is_none_or(|want| digest.in_inbox() == want)
            && self.snoozed.is_none_or(|want| snoozed == want)
            && self
                .label
                .as_ref()
                .is_none_or(|label| digest.labels.contains(label.as_str()))
    }
}

impl Listing {
    #[must_use]
    pub fn loses(&self, edit: &Edit) -> bool {
        if edit.scope() != Scope::WholeThread {
            return false;
        }
        let adds = |label: SystemLabel| edit.adds().iter().any(|l| l.as_str() == label.id());
        let removes = |label: &str| edit.removes().iter().any(|l| l.as_str() == label);
        let leaves_live_mail = adds(SystemLabel::Trash) || adds(SystemLabel::Spam);
        let crosses_inbox = match self.in_inbox {
            Some(true) => removes(SystemLabel::Inbox.id()),
            Some(false) => adds(SystemLabel::Inbox),
            None => false,
        };
        let crosses_snooze = match (self.snoozed, edit.snooze()) {
            (Some(true), Some(SnoozeEdit::Clear)) | (Some(false), Some(SnoozeEdit::Set(_))) => true,
            (Some(_) | None, _) => false,
        };
        let loses_label = self.label.as_ref().is_some_and(|l| removes(l.as_str()));
        (self.live && leaves_live_mail) || crosses_inbox || crosses_snooze || loses_label
    }

    #[must_use]
    pub fn required_label(&self) -> Option<LabelId> {
        if self.in_inbox == Some(true) {
            return Some(SystemLabel::Inbox.label_id());
        }
        self.label.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GmailListing {
    Query(&'static str),
    Label {
        label: LabelId,
        include_spam_trash: bool,
    },
}

impl View {
    #[must_use]
    pub const fn has_gmail_listing(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::AllMail | Self::Trash | Self::Spam | Self::Label { .. }
        )
    }

    #[must_use]
    pub fn into_gmail_listing(self) -> Option<GmailListing> {
        match self {
            Self::Done => Some(GmailListing::Query("-in:inbox -in:draft")),
            Self::AllMail => Some(GmailListing::Query("-in:draft")),
            Self::Trash => Some(GmailListing::Label {
                label: SystemLabel::Trash.label_id(),
                include_spam_trash: true,
            }),
            Self::Spam => Some(GmailListing::Label {
                label: SystemLabel::Spam.label_id(),
                include_spam_trash: true,
            }),
            Self::Label { label } => Some(GmailListing::Label {
                label,
                include_spam_trash: false,
            }),
            Self::Inbox | Self::Snoozed | Self::Starred | Self::Sent | Self::Drafts => None,
        }
    }
}
