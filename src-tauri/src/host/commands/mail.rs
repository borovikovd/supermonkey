use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{BlockResult, BlockedSenders, CommandError, ModifyAction, Unsubscribed};
use crate::model::{AccountId, AttachmentId, LabelId, ThreadId, UndoEntryId};

#[tauri::command]
pub(super) async fn modify_threads(
    session: State<'_, Session>,
    action: ModifyAction,
) -> Result<Option<UndoEntryId>, CommandError> {
    Ok(session.core().modify_threads(action).await?)
}

#[tauri::command]
pub(super) async fn create_label(
    session: State<'_, Session>,
    account: AccountId,
    id: LabelId,
    name: String,
    apply: Option<ModifyAction>,
) -> Result<Option<UndoEntryId>, CommandError> {
    Ok(session
        .core()
        .create_label(account, id, name, apply)
        .await?)
}

#[tauri::command]
pub(super) async fn undo(
    session: State<'_, Session>,
    account: AccountId,
    entry: Option<UndoEntryId>,
) -> Result<bool, CommandError> {
    Ok(session.core().undo(account, entry).await?)
}

#[tauri::command]
pub(super) async fn unsubscribe(
    session: State<'_, Session>,
    account: AccountId,
    thread: ThreadId,
) -> Result<Unsubscribed, CommandError> {
    Ok(session.core().unsubscribe(account, thread).await?)
}

#[tauri::command]
pub(super) async fn block(
    session: State<'_, Session>,
    account: AccountId,
    thread: ThreadId,
    domain: bool,
) -> Result<BlockResult, CommandError> {
    Ok(session.core().block(account, thread, domain).await?)
}

#[tauri::command]
pub(super) async fn blocked_senders(
    session: State<'_, Session>,
    account: AccountId,
) -> Result<BlockedSenders, CommandError> {
    Ok(session.core().blocked_senders(account).await?)
}

#[tauri::command]
pub(super) async fn unblock(
    session: State<'_, Session>,
    account: AccountId,
    id: String,
) -> Result<(), CommandError> {
    Ok(session.core().unblock(account, &id).await?)
}

#[tauri::command]
pub(super) async fn open_attachment(
    session: State<'_, Session>,
    attachment: AttachmentId,
) -> Result<(), CommandError> {
    Ok(session.core().open_attachment(attachment).await?)
}
