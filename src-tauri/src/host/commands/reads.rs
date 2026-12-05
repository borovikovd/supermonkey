use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{
    AccountSummary, AppState, CommandError, ContactSuggestion, ConversationData, ListQuery,
    ListRow, ListSnapshot, MessageBody, SnoozeChoice,
};
use crate::model::{AccountId, MessageId, ThreadId};

#[tauri::command]
pub(super) async fn get_app_state(session: State<'_, Session>) -> Result<AppState, CommandError> {
    Ok(session.core().get_app_state().await?)
}

#[tauri::command]
pub(super) async fn get_account_summary(
    session: State<'_, Session>,
    account: AccountId,
) -> Result<Option<AccountSummary>, CommandError> {
    Ok(session.core().get_account_summary(account).await?)
}

#[tauri::command]
pub(super) async fn get_list(
    session: State<'_, Session>,
    key: ListQuery,
) -> Result<ListSnapshot, CommandError> {
    Ok(session.core().get_list(key).await?)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
pub(super) fn watch_listing(session: State<'_, Session>, key: ListQuery) {
    session.core().watch_listing(key);
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command deserializes owned command arguments from IPC"
)]
#[tauri::command]
pub(super) fn unwatch_listing(session: State<'_, Session>, key: ListQuery) {
    session.core().unwatch_listing(&key);
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command deserializes owned command arguments from IPC"
)]
#[tauri::command]
pub(super) fn more_results(session: State<'_, Session>, key: ListQuery) {
    session.core().more_results(&key);
}

#[tauri::command]
pub(super) async fn get_conversation(
    session: State<'_, Session>,
    thread: ThreadId,
    trash_mode: bool,
    open: bool,
) -> Result<ConversationData, CommandError> {
    Ok(session
        .core()
        .get_conversation(thread, trash_mode, open)
        .await?)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
pub(super) fn close_conversation(session: State<'_, Session>, thread: ThreadId, open: bool) {
    session.core().close_conversation(thread, open);
}

#[tauri::command]
pub(super) async fn fetch_rows(
    session: State<'_, Session>,
    drafts: bool,
    keys: Vec<String>,
) -> Result<Vec<ListRow>, CommandError> {
    Ok(session.core().fetch_rows(drafts, keys).await?)
}

#[tauri::command]
pub(super) async fn get_bodies(
    session: State<'_, Session>,
    ids: Vec<MessageId>,
) -> Result<Vec<MessageBody>, CommandError> {
    Ok(session.core().get_bodies(ids).await?)
}

#[tauri::command]
pub(super) async fn autocomplete(
    session: State<'_, Session>,
    account: AccountId,
    query: String,
) -> Result<Vec<ContactSuggestion>, CommandError> {
    Ok(session.core().autocomplete(account, query).await?)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
pub(super) fn snooze_options(session: State<'_, Session>, text: &str) -> Vec<SnoozeChoice> {
    session.core().snooze_options(text)
}

#[tauri::command]
pub(super) async fn sender_threads(
    session: State<'_, Session>,
    account: AccountId,
    thread: ThreadId,
) -> Result<Vec<ThreadId>, CommandError> {
    Ok(session.core().sender_threads(account, thread).await?)
}
