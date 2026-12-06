use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{
    ActionOutcome, BlockResult, BlockedSenders, CommandError, UndoOutcome, Unsubscribed,
};
use crate::model::{
    AccountId, AttachmentId, LabelId, Millis, ThreadAction, ThreadId, UndoEntryId, View,
};

#[tauri::command]
pub(super) async fn mark_done(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::MarkDone)
        .await?)
}

#[tauri::command]
pub(super) async fn return_to_inbox(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::ReturnToInbox)
        .await?)
}

#[tauri::command]
pub(super) async fn trash_threads(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::Trash)
        .await?)
}

#[tauri::command]
pub(super) async fn spam_threads(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::Spam)
        .await?)
}

#[tauri::command]
pub(super) async fn snooze_threads(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
    until: Millis,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::Snooze(until))
        .await?)
}

#[tauri::command]
pub(super) async fn mark_read(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::MarkRead)
        .await?)
}

#[tauri::command]
pub(super) async fn mark_read_on_open(
    session: State<'_, Session>,
    account: AccountId,
    thread: ThreadId,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, vec![thread], ThreadAction::MarkReadOnOpen)
        .await?)
}

#[tauri::command]
pub(super) async fn mark_unread(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::MarkUnread)
        .await?)
}

#[tauri::command]
pub(super) async fn star_threads(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::Star)
        .await?)
}

#[tauri::command]
pub(super) async fn unstar_threads(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::Unstar)
        .await?)
}

#[tauri::command]
pub(super) async fn add_label(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
    label: LabelId,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::AddLabel(label))
        .await?)
}

#[tauri::command]
pub(super) async fn remove_label(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
    label: LabelId,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::RemoveLabel(label))
        .await?)
}

#[tauri::command]
pub(super) async fn remove_from_view(
    session: State<'_, Session>,
    account: AccountId,
    threads: Vec<ThreadId>,
    view: View,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .apply_thread_action(account, threads, ThreadAction::RemoveFromView(view))
        .await?)
}

#[tauri::command]
pub(super) async fn create_label(
    session: State<'_, Session>,
    account: AccountId,
    id: LabelId,
    name: String,
    threads: Vec<ThreadId>,
) -> Result<ActionOutcome, CommandError> {
    Ok(session
        .core()
        .create_label(account, id, name, threads)
        .await?)
}

#[tauri::command]
pub(super) async fn undo(
    session: State<'_, Session>,
    account: AccountId,
    entry: Option<UndoEntryId>,
) -> Result<UndoOutcome, CommandError> {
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
