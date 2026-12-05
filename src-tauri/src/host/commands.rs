use tauri::State;

use crate::engine::CoreError;
use crate::host::session::Session;
use crate::model::ipc::{
    AccountSummary, AppState, BlockResult, BlockedSenders, CommandError, ContactSuggestion,
    ConversationData, DraftAttachment, DraftSave, DraftState, LaunchInfo, ListQuery, ListRow,
    ListSnapshot, MessageBody, ModifyAction, Setting, SnoozeChoice, SplitInfo, Unsubscribed,
};
use crate::model::{
    AccountId, AttachmentId, DraftId, LabelId, MessageId, NoticeId, OutboxId, PinKind, SplitId,
    ThreadId, UndoEntryId,
};

macro_rules! tauri_cmd {
    (async $name:ident ($session:ident $(, $arg:ident : $ty:ty)*) -> $ret:ty $body:block) => {
        #[tauri::command]
        pub(super) async fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> Result<$ret, CommandError> $body
    };
    (sync $name:ident ($session:ident $(, $arg:ident : $ty:ty)*) -> $ret:ty $body:block) => {
        #[tauri::command]
        pub(super) fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> Result<$ret, CommandError> $body
    };
    (ok $name:ident ($session:ident $(, $arg:ident : $ty:ty)*) -> $ret:ty $body:block) => {
        #[tauri::command]
        pub(super) fn $name(
            $session: State<'_, Session>,
            $($arg: $ty,)*
        ) -> $ret $body
    };
}

tauri_cmd!(async connect(s) -> LaunchInfo { s.connect().await });
tauri_cmd!(sync get_app_state(s) -> AppState { s.core().get_app_state().map_err(CoreError::into_command_error) });
tauri_cmd!(sync get_account_summary(s, account: AccountId) -> Option<AccountSummary> {
    s.core().get_account_summary(account).map_err(CoreError::into_command_error)
});
tauri_cmd!(sync get_list(s, key: ListQuery) -> ListSnapshot {
    s.core().get_list(&key).map_err(CoreError::into_command_error)
});
tauri_cmd!(ok watch_listing(s, key: ListQuery) -> () { s.core().watch_listing(key); });
tauri_cmd!(ok unwatch_listing(s, key: ListQuery) -> () { s.core().unwatch_listing(&key); });
tauri_cmd!(ok more_results(s, key: ListQuery) -> () { s.core().more_results(&key); });
tauri_cmd!(sync get_conversation(s, thread: ThreadId, trash_mode: bool, open: bool) -> ConversationData {
    s.core().get_conversation(thread, trash_mode, open).map_err(CoreError::into_command_error)
});
tauri_cmd!(ok close_conversation(s, thread: ThreadId, open: bool) -> () {
    s.core().close_conversation(thread, open);
});
tauri_cmd!(sync open_draft(s, draft: DraftId) -> DraftState {
    s.core().open_draft(draft).map_err(CoreError::into_command_error)
});
tauri_cmd!(sync get_draft(s, draft: DraftId) -> DraftState {
    s.core().get_draft(&draft).map_err(CoreError::into_command_error)
});
tauri_cmd!(sync fetch_rows(s, drafts: bool, keys: Vec<String>) -> Vec<ListRow> {
    s.core().fetch_rows(drafts, keys).map_err(CoreError::into_command_error)
});
tauri_cmd!(sync get_bodies(s, ids: Vec<MessageId>) -> Vec<MessageBody> {
    s.core().get_bodies(&ids).map_err(CoreError::into_command_error)
});
tauri_cmd!(sync autocomplete(s, account: AccountId, query: String) -> Vec<ContactSuggestion> {
    s.core().autocomplete(account, &query).map_err(CoreError::into_command_error)
});
tauri_cmd!(ok snooze_options(s, text: String) -> Vec<SnoozeChoice> {
    s.core().snooze_options(&text)
});
tauri_cmd!(async modify_threads(s, action: ModifyAction) -> Option<UndoEntryId> {
    s.core().modify_threads(action).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async create_label(s, account: AccountId, id: LabelId, name: String, apply: Option<ModifyAction>) -> Option<UndoEntryId> {
    s.core().create_label(account, id, name, apply).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async undo(s, account: AccountId, entry: Option<UndoEntryId>) -> bool {
    s.core().undo(account, entry).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async save_draft(s, draft: DraftId, save: DraftSave) -> () {
    s.core().save_draft(draft, save).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async close_composer(s, draft: DraftId) -> () {
    s.core().close_composer(draft).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async send_draft(s, draft: DraftId) -> UndoEntryId {
    s.core().send_draft(draft).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async discard_draft(s, draft: DraftId) -> () {
    s.core().discard_draft(draft).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async close_toast(s, outbox: OutboxId) -> () {
    s.core().close_toast(outbox).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async ack_notice(s, notice: NoticeId) -> () {
    s.core().ack_notice(notice).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async set_setting(s, setting: Setting) -> () {
    s.core().set_setting(setting).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async pin_split(s, account: AccountId, kind: PinKind, value: String, split: SplitId) -> UndoEntryId {
    s.core().pin_split(account, kind, value, split).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async save_splits(s, account: AccountId, splits: Vec<SplitInfo>, deleted: Vec<SplitId>) -> () {
    s.core().save_splits(account, splits, deleted).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async remove_account(s, account: AccountId) -> () {
    s.core().remove_account(account).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async add_account(s) -> AccountId {
    s.core().add_account().await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async sign_in_again(s, account: AccountId) -> () {
    s.core().sign_in_again(account).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async add_attachment(s, draft: DraftId, filename: String, mime_type: String, data: String) -> DraftAttachment {
    s.core().add_attachment(draft, filename, mime_type, &data).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async open_attachment(s, attachment: AttachmentId) -> () {
    s.core().open_attachment(attachment).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(sync open_url(s, url: String) -> () {
    s.core().open_url(&url).map_err(CoreError::into_command_error)
});
tauri_cmd!(async unsubscribe(s, account: AccountId, thread: ThreadId) -> Unsubscribed {
    s.core().unsubscribe(account, thread).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async block(s, account: AccountId, thread: ThreadId, domain: bool) -> BlockResult {
    s.core().block(account, thread, domain).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async blocked_senders(s, account: AccountId) -> BlockedSenders {
    s.core().blocked_senders(account).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(async unblock(s, account: AccountId, id: String) -> () {
    s.core().unblock(account, &id).await.map_err(CoreError::into_command_error)
});
tauri_cmd!(sync sender_threads(s, account: AccountId, thread: ThreadId) -> Vec<ThreadId> {
    s.core().sender_threads(account, thread).map_err(CoreError::into_command_error)
});
tauri_cmd!(ok quit_now(s) -> () { s.quit_now(); });
tauri_cmd!(ok perf_report(s, action: String, ms: f64, budget: f64) -> () {
    s.perf_report(&action, ms, budget);
});

pub(super) fn handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        connect,
        get_app_state,
        get_account_summary,
        get_list,
        watch_listing,
        unwatch_listing,
        more_results,
        get_conversation,
        close_conversation,
        open_draft,
        get_draft,
        fetch_rows,
        get_bodies,
        autocomplete,
        snooze_options,
        modify_threads,
        create_label,
        undo,
        save_draft,
        close_composer,
        send_draft,
        discard_draft,
        close_toast,
        ack_notice,
        set_setting,
        pin_split,
        save_splits,
        remove_account,
        add_account,
        sign_in_again,
        add_attachment,
        open_attachment,
        open_url,
        unsubscribe,
        block,
        blocked_senders,
        unblock,
        sender_threads,
        quit_now,
        perf_report,
    ]
}
