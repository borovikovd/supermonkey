use super::contract::RejectReason;
use super::mail::ThreadState;
use super::triage::ThreadChange;
use super::undo::UndoAction;
use super::vocabulary::{
    AccountId, DraftId, DraftRecord, GmailMessageId, LabelId, NoticeKind, OutboxId, OutboxItem,
    PinKind, SplitId, ThreadId, UndoEntryId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    message: String,
    reason: RejectReason,
}

impl Refusal {
    #[must_use]
    pub fn into_parts(self) -> (String, RejectReason) {
        (self.message, self.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Refused(Refusal),
    Broken,
}

pub type Answer<T> = Result<T, Stop>;
pub type Verdict = Answer<()>;

pub(in crate::spec) fn refuse<T>(message: impl Into<String>) -> Answer<T> {
    Err(Stop::Refused(Refusal {
        message: message.into(),
        reason: RejectReason::Other,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GmailChange<'a> {
    pub messages: &'a [GmailMessageId],
    pub add: &'a [LabelId],
    pub remove: &'a [LabelId],
    pub if_refused: IfRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfRefused {
    Revert,
    Keep,
}

pub trait Mailbox {
    fn has_account(&mut self, account: AccountId) -> Answer<bool>;

    fn thread(&mut self, account: AccountId, id: ThreadId) -> Answer<Option<ThreadState>>;
    fn change_thread(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        change: &ThreadChange,
        gmail: GmailChange<'_>,
    ) -> Verdict;
    fn revert_thread(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        back: &ThreadChange,
        gmail: &[GmailChange<'_>],
    ) -> Verdict;
    fn notice(
        &mut self,
        account: AccountId,
        kind: NoticeKind,
        about: ThreadId,
        message: &str,
    ) -> Verdict;

    fn offer_undo(&mut self, account: AccountId, undo: &UndoAction) -> Verdict;
    fn take_undo(&mut self, account: AccountId, entry: UndoEntryId) -> Answer<Option<UndoAction>>;

    fn split_exists(&mut self, account: AccountId, split: SplitId) -> Answer<bool>;
    fn pin(&mut self, account: AccountId, kind: PinKind, value: &str, split: SplitId) -> Verdict;
    fn unpin(&mut self, account: AccountId, kind: PinKind, value: &str) -> Verdict;

    fn draft(&mut self, id: &DraftId) -> Answer<Option<DraftRecord>>;
    fn send_later(&mut self, draft: DraftRecord, delay_ms: i64) -> Answer<OutboxId>;

    fn sending(&mut self, id: OutboxId) -> Answer<Option<OutboxItem>>;
    fn save_sending(&mut self, sending: &OutboxItem) -> Verdict;
    fn request_undo(&mut self, sending: &OutboxItem) -> Verdict;
    fn return_to_drafts(&mut self, sending: &OutboxItem) -> Verdict;
    fn trash_sent_copy(&mut self, sending: &OutboxItem, message: &GmailMessageId) -> Verdict;
    fn forget_sending(&mut self, sending: &OutboxItem) -> Verdict;
    fn end_undo_of(&mut self, sending: &OutboxItem) -> Verdict;
    fn sent_copy_arrived(&mut self, sending: &OutboxItem) -> Answer<bool>;
}
