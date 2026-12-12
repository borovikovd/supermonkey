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
        $tag:ident => $command:ident { $($(#[$attr:meta])* $arg:ident: $ty:ty),* $(,)? } -> $reply:ty;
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

        impl Command {
            #[must_use]
            pub const fn tag(&self) -> &'static str {
                match self {
                    $(Self::$command { .. } => stringify!($tag),)+
                }
            }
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
    connect => Connect {} -> LaunchInfo;
    get_app_state => GetAppState {} -> AppState;
    get_account_summary => GetAccountSummary { account: AccountId } -> Option<AccountSummary>;
    get_list => GetList { key: ListQuery } -> ListSnapshot;
    watch_listing => WatchListing { key: ListQuery } -> ();
    unwatch_listing => UnwatchListing { key: ListQuery } -> ();
    more_results => MoreResults { key: ListQuery } -> ();
    get_conversation => GetConversation {
        thread: ThreadId,
        trash_mode: bool,
        open: bool,
    } -> ConversationData;
    close_conversation => CloseConversation {
        thread: ThreadId,
        open: bool,
    } -> ();
    open_draft => OpenDraft { draft: DraftId } -> DraftState;
    get_draft => GetDraft { draft: DraftId } -> DraftState;
    fetch_rows => FetchRows {
        drafts: bool,
        keys: Vec<String>,
    } -> Vec<ListRow>;
    get_bodies => GetBodies { ids: Vec<MessageId> } -> Vec<MessageBody>;
    autocomplete => Autocomplete {
        account: AccountId,
        query: String,
    } -> Vec<ContactSuggestion>;
    snooze_options => SnoozeOptions { text: String } -> Vec<SnoozeChoice>;
    mark_done => MarkDone {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    return_to_inbox => ReturnToInbox {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    trash_threads => TrashThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    spam_threads => SpamThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    snooze_threads => SnoozeThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
        until: Millis,
    } -> ActionOutcome;
    mark_read => MarkRead {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    mark_read_on_open => MarkReadOnOpen {
        account: AccountId,
        thread: ThreadId,
    } -> ActionOutcome;
    mark_unread => MarkUnread {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    star_threads => StarThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    unstar_threads => UnstarThreads {
        account: AccountId,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    add_label => AddLabel {
        account: AccountId,
        threads: Vec<ThreadId>,
        label: LabelId,
    } -> ActionOutcome;
    remove_label => RemoveLabel {
        account: AccountId,
        threads: Vec<ThreadId>,
        label: LabelId,
    } -> ActionOutcome;
    remove_from_view => RemoveFromView {
        account: AccountId,
        threads: Vec<ThreadId>,
        view: View,
    } -> ActionOutcome;
    create_label => CreateLabel {
        account: AccountId,
        id: LabelId,
        name: String,
        threads: Vec<ThreadId>,
    } -> ActionOutcome;
    undo => Undo {
        account: AccountId,
        entry: Option<UndoEntryId>,
    } -> UndoOutcome;
    save_draft => SaveDraft {
        draft: DraftId,
        save: DraftSave,
    } -> ();
    close_composer => CloseComposer { draft: DraftId } -> ();
    send_draft => SendDraft { draft: DraftId } -> CommittedUndo;
    discard_draft => DiscardDraft { draft: DraftId } -> Rev;
    close_toast => CloseToast { outbox: OutboxId } -> ();
    ack_notice => AckNotice { notice: NoticeId } -> ();
    set_setting => SetSetting { setting: Setting } -> ();
    pin_split => PinSplit {
        account: AccountId,
        kind: PinKind,
        value: String,
        split: SplitId,
    } -> CommittedUndo;
    save_splits => SaveSplits {
        account: AccountId,
        splits: Vec<SplitInfo>,
        #[ts(type = "number[]")]
        deleted: Vec<SplitId>,
    } -> ();
    remove_account => RemoveAccount { account: AccountId } -> ();
    add_account => AddAccount {} -> AccountId;
    sign_in_again => SignInAgain { account: AccountId } -> ();
    add_attachment => AddAttachment {
        draft: DraftId,
        filename: String,
        mime_type: String,
        data: String,
    } -> DraftAttachment;
    open_attachment => OpenAttachment { attachment: AttachmentId } -> ();
    open_url => OpenUrl { url: String } -> ();
    unsubscribe => Unsubscribe {
        account: AccountId,
        thread: ThreadId,
    } -> Unsubscribed;
    block => Block {
        account: AccountId,
        thread: ThreadId,
        domain: bool,
    } -> BlockResult;
    blocked_senders => BlockedSenders { account: AccountId } -> BlockedSenders;
    unblock => Unblock {
        account: AccountId,
        id: String,
    } -> ();
    sender_threads => SenderThreads {
        account: AccountId,
        thread: ThreadId,
    } -> Vec<ThreadId>;
    quit_now => QuitNow {} -> ();
    perf_report => PerfReport {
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

#[derive(Serialize)]
struct NotificationOpenPayload {
    account: AccountId,
    thread: Option<ThreadId>,
}

impl AppEvent {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::DbChanged(_) => "db-changed",
            Self::NotificationOpen { .. } => "notification-open",
            Self::QuitRequested => "quit-requested",
            Self::ResyncAll => "resync-all",
        }
    }

    pub fn payload_json(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::DbChanged(payload) => serde_json::to_string(payload),
            Self::NotificationOpen { account, thread } => {
                serde_json::to_string(&NotificationOpenPayload {
                    account: *account,
                    thread: *thread,
                })
            }
            Self::QuitRequested | Self::ResyncAll => Ok("null".to_owned()),
        }
    }
}
