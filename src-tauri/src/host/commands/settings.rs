use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{CommandError, CommittedUndo, Setting, SplitInfo};
use crate::model::{AccountId, NoticeId, PinKind, SplitId};

#[tauri::command]
pub(super) async fn ack_notice(
    session: State<'_, Session>,
    notice: NoticeId,
) -> Result<(), CommandError> {
    Ok(session.core().ack_notice(notice).await?)
}

#[tauri::command]
pub(super) async fn set_setting(
    session: State<'_, Session>,
    setting: Setting,
) -> Result<(), CommandError> {
    Ok(session.core().set_setting(setting).await?)
}

#[tauri::command]
pub(super) async fn pin_split(
    session: State<'_, Session>,
    account: AccountId,
    kind: PinKind,
    value: String,
    split: SplitId,
) -> Result<CommittedUndo, CommandError> {
    Ok(session
        .core()
        .pin_split(account, kind, value, split)
        .await?)
}

#[tauri::command]
pub(super) async fn save_splits(
    session: State<'_, Session>,
    account: AccountId,
    splits: Vec<SplitInfo>,
    deleted: Vec<SplitId>,
) -> Result<(), CommandError> {
    Ok(session.core().save_splits(account, splits, deleted).await?)
}

#[tauri::command]
pub(super) async fn add_account(session: State<'_, Session>) -> Result<AccountId, CommandError> {
    Ok(session.core().add_account().await?)
}

#[tauri::command]
pub(super) async fn sign_in_again(
    session: State<'_, Session>,
    account: AccountId,
) -> Result<(), CommandError> {
    Ok(session.core().sign_in_again(account).await?)
}

#[tauri::command]
pub(super) async fn remove_account(
    session: State<'_, Session>,
    account: AccountId,
) -> Result<(), CommandError> {
    Ok(session.core().remove_account(account).await?)
}
