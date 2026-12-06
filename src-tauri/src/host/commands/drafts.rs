use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{CommandError, CommittedUndo, DraftAttachment, DraftSave, DraftState};
use crate::model::{DraftId, OutboxId, Rev};

#[tauri::command]
pub(super) async fn open_draft(
    session: State<'_, Session>,
    draft: DraftId,
) -> Result<DraftState, CommandError> {
    Ok(session.core().open_draft(draft).await?)
}

#[tauri::command]
pub(super) async fn get_draft(
    session: State<'_, Session>,
    draft: DraftId,
) -> Result<DraftState, CommandError> {
    Ok(session.core().get_draft(draft).await?)
}

#[tauri::command]
pub(super) async fn save_draft(
    session: State<'_, Session>,
    draft: DraftId,
    save: DraftSave,
) -> Result<(), CommandError> {
    Ok(session.core().save_draft(draft, save).await?)
}

#[tauri::command]
pub(super) async fn close_composer(
    session: State<'_, Session>,
    draft: DraftId,
) -> Result<(), CommandError> {
    Ok(session.core().close_composer(draft).await?)
}

#[tauri::command]
pub(super) async fn send_draft(
    session: State<'_, Session>,
    draft: DraftId,
) -> Result<CommittedUndo, CommandError> {
    Ok(session.core().send_draft(draft).await?)
}

#[tauri::command]
pub(super) async fn discard_draft(
    session: State<'_, Session>,
    draft: DraftId,
) -> Result<Rev, CommandError> {
    Ok(session.core().discard_draft(draft).await?)
}

#[tauri::command]
pub(super) async fn add_attachment(
    session: State<'_, Session>,
    draft: DraftId,
    filename: String,
    mime_type: String,
    data: String,
) -> Result<DraftAttachment, CommandError> {
    Ok(session
        .core()
        .add_attachment(draft, filename, mime_type, data)
        .await?)
}

#[tauri::command]
pub(super) async fn close_toast(
    session: State<'_, Session>,
    outbox: OutboxId,
) -> Result<(), CommandError> {
    Ok(session.core().close_toast(outbox).await?)
}
