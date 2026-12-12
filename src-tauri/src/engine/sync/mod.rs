pub(super) mod drafts;
pub(super) mod ingest;
mod manager;
mod ops;
mod outbox;
mod pull;
mod queue;
pub(super) mod worker;

pub(super) use manager::{AccountGmail, AccountManager, GmailEnv};
