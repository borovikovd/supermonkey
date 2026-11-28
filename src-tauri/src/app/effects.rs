use crate::app::contract::{RejectReason, SubKey};
use crate::app::model::{
    AccountId, ActionNo, DraftId, DraftRecord, GmailDraftId, GmailMessageId, LabelId, LabelSet,
    MessageId, Millis, NoticeId, OutboxId, OutboxItem, PinKind, SettingKey, Split, SplitId, SubId,
    Thread, ThreadChange, ThreadId, UndoAction, UndoEntryId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub message: String,
    pub reason: RejectReason,
}

impl Refusal {
    #[must_use]
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            reason: RejectReason::Other,
        }
    }

    #[must_use]
    pub fn split_rule(split: SplitId, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            reason: RejectReason::SplitRule { split },
        }
    }
}

#[derive(Debug)]
pub enum AppError<E> {
    Refusal(Refusal),
    Store(E),
}

impl<E> AppError<E> {
    #[must_use]
    pub fn refuse(message: impl Into<String>) -> Self {
        Self::Refusal(Refusal::other(message))
    }
}

impl<E> From<E> for AppError<E> {
    fn from(value: E) -> Self {
        Self::Store(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadMeta {
    pub account: AccountId,
    pub snooze_until: Option<Millis>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLabels {
    pub id: MessageId,
    pub thread: ThreadId,
    pub labels: LabelSet,
}

pub trait MailView {
    type Error;

    fn account_exists(&self, account: AccountId) -> Result<bool, Self::Error>;
    fn account_email(&self, account: AccountId) -> Result<Option<String>, Self::Error>;
    fn account_ids(&self) -> Result<Vec<AccountId>, Self::Error>;
    fn thread_meta(&self, thread: ThreadId) -> Result<Option<ThreadMeta>, Self::Error>;
    fn thread(&self, thread: ThreadId) -> Result<Thread, Self::Error>;
    fn message_by_gmail(
        &self,
        account: AccountId,
        gmail_id: &GmailMessageId,
    ) -> Result<Option<MessageLabels>, Self::Error>;
    fn due_snoozes(&self, now: Millis) -> Result<Vec<(AccountId, ThreadId)>, Self::Error>;
    fn undo_entry(
        &self,
        account: AccountId,
        entry: UndoEntryId,
    ) -> Result<Option<UndoAction>, Self::Error>;
    fn split_ids(&self, account: AccountId) -> Result<Vec<SplitId>, Self::Error>;
    fn draft(&self, id: &DraftId) -> Result<Option<DraftRecord>, Self::Error>;
    fn drafts_for_account(&self, account: AccountId) -> Result<Vec<DraftRecord>, Self::Error>;
    fn outbox(&self, id: OutboxId) -> Result<Option<OutboxItem>, Self::Error>;
    fn outbox_draft_ids(&self, account: AccountId) -> Result<Vec<DraftId>, Self::Error>;
    fn outbox_all(&self) -> Result<Vec<OutboxItem>, Self::Error>;
    fn attachment_files(&self, account: AccountId) -> Result<Vec<String>, Self::Error>;
    fn is_blank_html(&self, html: &str) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelOp {
    pub gmail_msg_ids: Vec<GmailMessageId>,
    pub add: Vec<LabelId>,
    pub remove: Vec<LabelId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOps {
    None,
    Changed,
    Scope(Vec<GmailMessageId>),
    Groups(Vec<LabelOp>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadStep {
    pub change: ThreadChange,
    pub labels: Vec<(MessageId, LabelSet)>,
    pub write_snooze: bool,
    pub ops: StepOps,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyThreads {
    pub account: AccountId,
    pub action: Option<ActionNo>,
    pub add: Vec<LabelId>,
    pub remove: Vec<LabelId>,
    pub steps: Vec<ThreadStep>,
    pub undo: Option<UndoEntryId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    ModifyThreads(ModifyThreads),
    CreateLabel {
        account: AccountId,
        action: ActionNo,
        id: LabelId,
        name: String,
    },
    SetPin {
        account: AccountId,
        kind: PinKind,
        value: String,
        split: SplitId,
        undo: Option<UndoEntryId>,
    },
    RemovePin {
        account: AccountId,
        kind: PinKind,
        value: String,
    },
    SaveSplits {
        account: AccountId,
        splits: Vec<Split>,
        deleted: Vec<SplitId>,
    },
    SetSetting {
        account: Option<AccountId>,
        key: SettingKey,
        on: bool,
    },
    DeleteNotice(NoticeId),
    RemoveAccountData(AccountId),
    StageReset,
    StageSubscribe {
        sub: SubId,
        key: SubKey,
    },
    StageUnsubscribe(SubId),
    DropComposer(DraftId),
    StopSearching(AccountId),
    KickOps(AccountId),
    KickOutbox(AccountId),
    KickSnooze,
    RefreshBadge,
    OpenConversation {
        account: AccountId,
        thread: ThreadId,
    },
    SubscribeList {
        sub: SubId,
        account: AccountId,
        key: SubKey,
    },
    MoreResults {
        sub: SubId,
    },
    Unsubscribe(SubId),
    ResetSubs,
    RemoveAccount {
        account: AccountId,
        email: String,
    },
    RemoveDraftFiles(DraftId),
    RemoveAttachmentFiles(Vec<String>),
    EnsureDraftAttachments {
        account: AccountId,
        draft: DraftId,
    },
    ReloadDraftFromGmail {
        account: AccountId,
        draft: DraftId,
        gmail_draft_id: GmailDraftId,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Effects(Vec<Effect>);

impl Effects {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn push(&mut self, effect: Effect) {
        self.0.push(effect);
    }

    pub fn append(&mut self, mut more: Self) {
        self.0.append(&mut more.0);
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Effect] {
        &self.0
    }
}

impl From<Vec<Effect>> for Effects {
    fn from(value: Vec<Effect>) -> Self {
        Self(value)
    }
}

impl IntoIterator for Effects {
    type Item = Effect;
    type IntoIter = std::vec::IntoIter<Effect>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
