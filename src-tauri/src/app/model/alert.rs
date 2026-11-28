use super::{GmailThreadId, ThreadId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMailAlert {
    pub thread_id: ThreadId,
    pub gmail_thread_id: GmailThreadId,
    pub sender: String,
    pub subject: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub account: String,
    pub thread: Option<ThreadId>,
    pub title: String,
    pub body: String,
}
