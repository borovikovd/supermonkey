use tauri::{Runtime, State};

use crate::host::session::Session;
use crate::model::ipc::{
    AccountSummary, ActionOutcome, AppState, BlockResult, BlockedSenders, Command, CommandError,
    CommittedUndo, ContactSuggestion, ConversationData, DraftAttachment, DraftSave, DraftState,
    LaunchInfo, ListQuery, ListRow, ListSnapshot, MessageBody, Setting, SnoozeChoice, SplitInfo,
    UndoOutcome, Unsubscribed,
};
use crate::model::{
    AccountId, AttachmentId, DraftId, LabelId, MessageId, Millis, NoticeId, OutboxId, PinKind, Rev,
    SplitId, ThreadAction, ThreadId, UndoEntryId, View,
};

#[cfg(feature = "web")]
fn encode<T: serde::Serialize>(value: T) -> Result<serde_json::Value, CommandError> {
    serde_json::to_value(value)
        .map_err(|err| crate::engine::CoreError::internal(err.to_string()).into_command_error())
}

macro_rules! define_command_fn {
    (async, $name:ident ($session:ident) { $($arg:ident : $ty:ty),* } -> $reply:ty => $body:expr) => {
        #[tauri::command]
        async fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> Result<$reply, CommandError> {
            $body
        }
    };
    (sync_try, $name:ident ($session:ident) { $($arg:ident : $ty:ty),* } -> $reply:ty => $body:expr) => {
        #[tauri::command(async)]
        fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> Result<$reply, CommandError> {
            $body
        }
    };
    (sync, $name:ident ($session:ident) { $($arg:ident : $ty:ty),* } -> $reply:ty => $body:expr) => {
        #[tauri::command(async)]
        fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> $reply {
            $body
        }
    };
}

#[cfg(feature = "web")]
macro_rules! dispatch_arm {
    (async, $reply:ty, $body:expr) => {{
        let out: Result<$reply, CommandError> = $body;
        encode(out?)
    }};
    (sync_try, $reply:ty, $body:expr) => {{
        let out: Result<$reply, CommandError> = $body;
        encode(out?)
    }};
    (sync, $reply:ty, $body:expr) => {{
        let out: $reply = $body;
        encode(out)
    }};
}

macro_rules! define_commands {
    ($(
        $mode:ident $name:ident / $variant:ident ($session:ident) { $($arg:ident : $ty:ty),* $(,)? } -> $reply:ty => $body:expr;
    )+) => {
        $(
            define_command_fn!($mode, $name ($session) { $($arg : $ty),* } -> $reply => $body);
        )+

        const _: fn(&Command) = |cmd| match cmd {
            $(Command::$variant { $($arg: _,)* } => {},)+
        };

        pub fn handler<R: Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
            tauri::generate_handler![$($name),+]
        }

        #[cfg(feature = "web")]
        pub(super) async fn dispatch_json(
            session: &Session,
            name: &str,
            args: serde_json::Value,
        ) -> Result<serde_json::Value, CommandError> {
            let cmd = Command::parse(name, args)?;
            match cmd {
                $(
                    Command::$variant { $($arg),* } => {
                        let $session = session;
                        dispatch_arm!($mode, $reply, $body)
                    }
                )+
            }
        }
    };
}

define_commands! {
    async connect / Connect (session) {} -> LaunchInfo => session.connect().await;
    sync_try open_url / OpenUrl (session) { url: String } -> () => Ok(session.core().open_url(&url)?);
    sync quit_now / QuitNow (session) {} -> () => session.quit_now();
    sync perf_report / PerfReport (session) { action: String, ms: f64, budget: f64 } -> () => session.perf_report(&action, ms, budget);
    async get_app_state / GetAppState (session) {} -> AppState => Ok(session.core().get_app_state().await?);
    async get_account_summary / GetAccountSummary (session) { account: AccountId } -> Option<AccountSummary> => Ok(session.core().get_account_summary(account).await?);
    async get_list / GetList (session) { key: ListQuery } -> ListSnapshot => Ok(session.core().get_list(key).await?);
    sync watch_listing / WatchListing (session) { key: ListQuery } -> () => session.core().watch_listing(key);
    sync unwatch_listing / UnwatchListing (session) { key: ListQuery } -> () => session.core().unwatch_listing(&key);
    sync more_results / MoreResults (session) { key: ListQuery } -> () => session.core().more_results(&key);
    async get_conversation / GetConversation (session) { thread: ThreadId, trash_mode: bool, open: bool } -> ConversationData => Ok(session.core().get_conversation(thread, trash_mode, open).await?);
    sync close_conversation / CloseConversation (session) { thread: ThreadId, open: bool } -> () => session.core().close_conversation(thread, open);
    async open_draft / OpenDraft (session) { draft: DraftId } -> DraftState => Ok(session.core().open_draft(draft).await?);
    async get_draft / GetDraft (session) { draft: DraftId } -> DraftState => Ok(session.core().get_draft(draft).await?);
    async fetch_rows / FetchRows (session) { drafts: bool, keys: Vec<String> } -> Vec<ListRow> => Ok(session.core().fetch_rows(drafts, keys).await?);
    async get_bodies / GetBodies (session) { ids: Vec<MessageId> } -> Vec<MessageBody> => Ok(session.core().get_bodies(ids).await?);
    async autocomplete / Autocomplete (session) { account: AccountId, query: String } -> Vec<ContactSuggestion> => Ok(session.core().autocomplete(account, query).await?);
    sync snooze_options / SnoozeOptions (session) { text: String } -> Vec<SnoozeChoice> => session.core().snooze_options(&text);
    async sender_threads / SenderThreads (session) { account: AccountId, thread: ThreadId } -> Vec<ThreadId> => Ok(session.core().sender_threads(account, thread).await?);
    async mark_done / MarkDone (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::MarkDone).await?);
    async return_to_inbox / ReturnToInbox (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::ReturnToInbox).await?);
    async trash_threads / TrashThreads (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::Trash).await?);
    async spam_threads / SpamThreads (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::Spam).await?);
    async snooze_threads / SnoozeThreads (session) { account: AccountId, threads: Vec<ThreadId>, until: Millis } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::Snooze(until)).await?);
    async mark_read / MarkRead (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::MarkRead).await?);
    async mark_read_on_open / MarkReadOnOpen (session) { account: AccountId, thread: ThreadId } -> ActionOutcome => Ok(session.core().apply_thread_action(account, vec![thread], ThreadAction::MarkReadOnOpen).await?);
    async mark_unread / MarkUnread (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::MarkUnread).await?);
    async star_threads / StarThreads (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::Star).await?);
    async unstar_threads / UnstarThreads (session) { account: AccountId, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::Unstar).await?);
    async add_label / AddLabel (session) { account: AccountId, threads: Vec<ThreadId>, label: LabelId } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::AddLabel(label)).await?);
    async remove_label / RemoveLabel (session) { account: AccountId, threads: Vec<ThreadId>, label: LabelId } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::RemoveLabel(label)).await?);
    async remove_from_view / RemoveFromView (session) { account: AccountId, threads: Vec<ThreadId>, view: View } -> ActionOutcome => Ok(session.core().apply_thread_action(account, threads, ThreadAction::RemoveFromView(view)).await?);
    async create_label / CreateLabel (session) { account: AccountId, id: LabelId, name: String, threads: Vec<ThreadId> } -> ActionOutcome => Ok(session.core().create_label(account, id, name, threads).await?);
    async undo / Undo (session) { account: AccountId, entry: Option<UndoEntryId> } -> UndoOutcome => Ok(session.core().undo(account, entry).await?);
    async save_draft / SaveDraft (session) { draft: DraftId, save: DraftSave } -> () => Ok(session.core().save_draft(draft, save).await?);
    async close_composer / CloseComposer (session) { draft: DraftId } -> () => Ok(session.core().close_composer(draft).await?);
    async send_draft / SendDraft (session) { draft: DraftId } -> CommittedUndo => Ok(session.core().send_draft(draft).await?);
    async discard_draft / DiscardDraft (session) { draft: DraftId } -> Rev => Ok(session.core().discard_draft(draft).await?);
    async close_toast / CloseToast (session) { outbox: OutboxId } -> () => Ok(session.core().close_toast(outbox).await?);
    async ack_notice / AckNotice (session) { notice: NoticeId } -> () => Ok(session.core().ack_notice(notice).await?);
    async set_setting / SetSetting (session) { setting: Setting } -> () => Ok(session.core().set_setting(setting).await?);
    async pin_split / PinSplit (session) { account: AccountId, kind: PinKind, value: String, split: SplitId } -> CommittedUndo => Ok(session.core().pin_split(account, kind, value, split).await?);
    async save_splits / SaveSplits (session) { account: AccountId, splits: Vec<SplitInfo>, deleted: Vec<SplitId> } -> () => Ok(session.core().save_splits(account, splits, deleted).await?);
    async remove_account / RemoveAccount (session) { account: AccountId } -> () => Ok(session.core().remove_account(account).await?);
    async add_account / AddAccount (session) {} -> AccountId => Ok(session.core().add_account().await?);
    async sign_in_again / SignInAgain (session) { account: AccountId } -> () => Ok(session.core().sign_in_again(account).await?);
    async add_attachment / AddAttachment (session) { draft: DraftId, filename: String, mime_type: String, data: String } -> DraftAttachment => Ok(session.core().add_attachment(draft, filename, mime_type, data).await?);
    async open_attachment / OpenAttachment (session) { attachment: AttachmentId } -> () => Ok(session.core().open_attachment(attachment).await?);
    async unsubscribe / Unsubscribe (session) { account: AccountId, thread: ThreadId } -> Unsubscribed => Ok(session.core().unsubscribe(account, thread).await?);
    async block / Block (session) { account: AccountId, thread: ThreadId, domain: bool } -> BlockResult => Ok(session.core().block(account, thread, domain).await?);
    async blocked_senders / BlockedSenders (session) { account: AccountId } -> BlockedSenders => Ok(session.core().blocked_senders(account).await?);
    async unblock / Unblock (session) { account: AccountId, id: String } -> () => Ok(session.core().unblock(account, &id).await?);
}
