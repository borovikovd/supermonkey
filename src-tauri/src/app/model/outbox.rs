use super::{
    AccountId, DraftId, GmailDraftId, GmailMessageId, Millis, OutboxId, OutboxState, Rev, ThreadId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxItem {
    pub id: OutboxId,
    pub account: AccountId,
    pub draft: DraftId,
    pub thread: Option<ThreadId>,
    pub send_after: Millis,
    pub state: OutboxState,
    pub gmail_draft_id: Option<GmailDraftId>,
    pub sent_message_id: Option<GmailMessageId>,
    pub undo_requested: bool,
    pub toast_closed: bool,
    pub delayed: bool,
    pub rev: Rev,
}
