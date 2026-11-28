mod alert;
pub mod contacts;
mod draft;
mod email;
mod ids;
mod modify;
mod outbox;
pub mod query;
pub mod snooze;
mod splits;
mod thread;
mod types;
mod undo;
mod unsubscribe;

pub use alert::{NewMailAlert, Notification};
pub use draft::{
    DraftAim, DraftAttachmentItem, DraftContentRef, DraftDefaults, DraftLifecycle, DraftRecord,
    DraftStage, GmailWrite, gmail_draft_aim, gmail_draft_kind,
};
pub use email::is_valid_email;
pub use ids::{
    AccountId, ActionNo, AttachmentId, DraftId, FilterId, GmailAttachmentId, GmailDraftId,
    GmailMessageId, GmailThreadId, HistoryId, LabelId, MessageId, Millis, NoticeId, OpId, OutboxId,
    PageToken, Rev, SplitId, SubId, ThreadId, UndoEntryId,
};
pub use modify::{
    LabelDelta, MessageChange, ModifyError, SnoozeEdit, ThreadChange, ThreadModify, plan_modify,
    snooze_after,
};
pub use outbox::OutboxItem;
pub use splits::{
    IMPORTANT_POSITION, OTHER_POSITION, Pin, Router, STARTER_SPLITS, Split, StarterSplit,
    check_split_rule, email_domain, is_person_to_person, split_position,
};
pub use thread::{
    Addressing, GmailListing, MessageFacts, ReplyTarget, Thread, ThreadDigest, addressing,
    is_forward_subject,
};
pub use types::{
    Addr, DraftKind, DraftWait, Identity, LabelSet, ModifyKind, NoticeKind, OpKind, OpQueue,
    OutboxState, PinKind, SendAsAddress, SettingKey, SplitKind, SyncStatus, SystemLabel,
    UnknownKind, View,
};
pub use undo::UndoAction;
pub use unsubscribe::{ListUnsubscribe, Mailto};
