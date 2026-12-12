use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::model::{
    AccountId, AttachmentId, DraftId, EventSeq, LabelId, MessageId, Millis, NoticeId, OutboxId,
    PinKind, Rev, SplitId, ThreadId, UndoEntryId, View,
};

use super::wire::{
    AccountSummary, ActionOutcome, AppState, BlockResult, BlockedSenders, CommittedUndo,
    ContactSuggestion, ConversationData, DbChanged, DraftAttachment, DraftSave, DraftState,
    LaunchInfo, ListQuery, ListRow, ListSnapshot, MessageBody, Setting, SnoozeChoice, SplitInfo,
    UndoOutcome, Unsubscribed,
};

macro_rules! impl_ts_primitive {
    ($prim:literal : $($ty:ty),+ $(,)?) => {
        $(
            impl TS for $ty {
                type WithoutGenerics = Self;
                type OptionInnerType = Self;

                fn name(_cfg: &ts_rs::Config) -> String {
                    $prim.to_owned()
                }

                fn inline(_cfg: &ts_rs::Config) -> String {
                    $prim.to_owned()
                }
            }
        )+
    };
}

impl_ts_primitive!(
    "number":
    AccountId,
    ThreadId,
    MessageId,
    SplitId,
    OutboxId,
    UndoEntryId,
    NoticeId,
    AttachmentId,
    Rev,
    EventSeq,
    Millis
);

impl_ts_primitive!("string": DraftId, LabelId);

macro_rules! commands {
    ($(
        $command:ident { $($(#[$attr:meta])* $arg:ident: $ty:ty),* $(,)? } -> $reply:ty;
    )+) => {
        #[derive(Serialize, Deserialize, TS)]
        #[serde(tag = "command", content = "args", rename_all = "snake_case")]
        #[ts(export)]
        pub enum Command {
            $(
                #[serde(rename_all = "camelCase")]
                $command {
                    $($(#[$attr])* $arg: $ty,)*
                },
            )+
        }

        #[derive(Deserialize, TS)]
        #[serde(tag = "command", content = "reply", rename_all = "snake_case")]
        #[ts(export)]
        pub enum CommandReply {
            $(
                $command($reply),
            )+
        }

        impl fmt::Debug for Command {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self {
                    $(Self::$command { .. } => stringify!($command),)+
                })
            }
        }

        impl fmt::Debug for CommandReply {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self {
                    $(Self::$command(_) => stringify!($command),)+
                })
            }
        }
    };
}

commands! {
    Connect {} -> LaunchInfo;
    GetAppState {} -> AppState;
    GetAccountSummary { account: AccountId } -> Option<AccountSummary>;
    GetList { key: ListQuery } -> ListSnapshot;
    WatchListing { key: ListQuery } -> ();
    UnwatchListing { key: ListQuery } -> ();
    MoreResults { key: ListQuery } -> ();
    GetConversation {
        thread: ThreadId,
        trash_mode: bool,
        open: bool,
    } -> ConversationData;
    CloseConversation {
        thread: ThreadId,
        open: bool,
    } -> ();
    OpenDraft { draft: DraftId } -> DraftState;
    GetDraft { draft: DraftId } -> DraftState;
    FetchRows {
        drafts: bool,
        keys: Vec<String>,
    } -> Vec<ListRow>;
    GetBodies { ids: Vec<MessageId> } -> Vec<MessageBody>;
    Autocomplete {
        account: AccountId,
        query: String,
    } -> Vec<ContactSuggestion>;
    SnoozeOptions { text: String } -> Vec<SnoozeChoice>;
    MarkDone {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    ReturnToInbox {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    TrashThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    SpamThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    SnoozeThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
        until: Millis,
    } -> ActionOutcome;
    MarkRead {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    MarkReadOnOpen {
        account: AccountId,
        thread: ThreadId,
    } -> ActionOutcome;
    MarkUnread {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    StarThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    UnstarThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    AddLabel {
        account: AccountId,
        threads: Vec<ThreadId>,
        label: LabelId,
    } -> ActionOutcome;
    RemoveLabel {
        account: AccountId,
        threads: Vec<ThreadId>,
        label: LabelId,
    } -> ActionOutcome;
    RemoveFromView {
        account: AccountId,
        threads: Vec<ThreadId>,
        view: View,
    } -> ActionOutcome;
    CreateLabel {
        account: AccountId,
        id: LabelId,
        name: String,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    Undo {
        account: AccountId,
        entry: Option<UndoEntryId>,
    } -> UndoOutcome;
    SaveDraft {
        draft: DraftId,
        save: DraftSave,
    } -> ();
    CloseComposer { draft: DraftId } -> ();
    SendDraft { draft: DraftId } -> CommittedUndo;
    DiscardDraft { draft: DraftId } -> Rev;
    CloseToast { outbox: OutboxId } -> ();
    AckNotice { notice: NoticeId } -> ();
    SetSetting { setting: Setting } -> ();
    PinSplit {
        account: AccountId,
        kind: PinKind,
        value: String,
        split: SplitId,
    } -> CommittedUndo;
    SaveSplits {
        account: AccountId,
        splits: Vec<SplitInfo>,
        #[ts(type = "number[]")]
        deleted: Vec<SplitId>,
    } -> ();
    RemoveAccount { account: AccountId } -> ();
    AddAccount {} -> AccountId;
    SignInAgain { account: AccountId } -> ();
    AddAttachment {
        draft: DraftId,
        filename: String,
        mime_type: String,
        data: String,
    } -> DraftAttachment;
    OpenAttachment { attachment: AttachmentId } -> ();
    OpenUrl { url: String } -> ();
    Unsubscribe {
        account: AccountId,
        thread: ThreadId,
    } -> Unsubscribed;
    Block {
        account: AccountId,
        thread: ThreadId,
        domain: bool,
    } -> BlockResult;
    BlockedSenders { account: AccountId } -> BlockedSenders;
    Unblock {
        account: AccountId,
        id: String,
    } -> ();
    SenderThreads {
        account: AccountId,
        thread: ThreadId,
    } -> Vec<ThreadId>;
    QuitNow {} -> ();
    PerfReport {
        action: String,
        ms: f64,
        budget: f64,
    } -> ();
}

impl Command {
    pub fn parse(name: &str, args: Value) -> Result<Self, CommandError> {
        let invoke = serde_json::Map::from_iter([
            ("command".to_owned(), Value::String(name.to_owned())),
            ("args".to_owned(), args),
        ]);
        #[expect(
            clippy::map_err_ignore,
            reason = "serde error can quote user text, which must never reach logs or UI"
        )]
        Self::deserialize(Value::Object(invoke)).map_err(|_| CommandError {
            kind: ErrorKind::Other,
            message: "Couldn't do that because of a bug in Supermonkey".to_owned(),
            split: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CommandError {
    pub kind: ErrorKind,
    pub message: String,
    pub split: Option<SplitId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ErrorKind {
    SignInCancelled,
    DraftGone,
    SplitRule,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "event", content = "payload", rename_all = "kebab-case")]
#[ts(export)]
pub enum AppEvent {
    DbChanged(DbChanged),
    NotificationOpen {
        account: AccountId,
        thread: Option<ThreadId>,
    },
    QuitRequested,
    ResyncAll,
}

impl AppEvent {
    pub fn parts(self) -> Result<(String, Value), serde_json::Error> {
        let mut event = serde_json::to_value(self)?;
        let name = if let Some(Value::String(name)) = event.get_mut("event").map(Value::take) {
            name
        } else {
            String::new()
        };
        let payload = event
            .get_mut("payload")
            .map(Value::take)
            .unwrap_or_default();
        Ok((name, payload))
    }
}
