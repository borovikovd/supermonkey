mod addressing;
pub mod contacts;
mod draft;
mod email;
mod ids;
mod outbox;
pub mod snooze;
mod splits;
mod types;

pub use addressing::{Addressing, ReplyTarget, addressing, is_forward_subject};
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
pub use outbox::OutboxItem;
pub use splits::{
    IMPORTANT_POSITION, OTHER_POSITION, Pin, STARTER_SPLITS, Split, StarterSplit, email_domain,
    is_person_to_person, split_position,
};
pub use types::{
    Addr, DraftKind, DraftWait, Identity, LabelSet, ModifyKind, NoticeKind, OpKind, OpQueue,
    OutboxState, PinKind, SendAsAddress, SettingKey, SplitKind, SyncStatus, SystemLabel,
    UnknownKind, View,
};
