use tauri::State;

use crate::host::session::Session;
use crate::model::ipc::{CommandError, LaunchInfo};

#[tauri::command]
pub(super) async fn connect(session: State<'_, Session>) -> Result<LaunchInfo, CommandError> {
    session.connect().await
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command(async)]
pub(super) fn open_url(session: State<'_, Session>, url: &str) -> Result<(), CommandError> {
    Ok(session.core().open_url(url)?)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
pub(super) fn quit_now(session: State<'_, Session>) {
    session.quit_now();
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
pub(super) fn perf_report(session: State<'_, Session>, action: &str, ms: f64, budget: f64) {
    session.perf_report(action, ms, budget);
}
