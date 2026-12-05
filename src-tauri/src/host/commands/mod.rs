mod drafts;
mod mail;
mod reads;
mod settings;

use tauri::{Runtime, State};

use crate::host::session::Session;
use crate::model::ipc::{CommandError, LaunchInfo};

#[tauri::command]
async fn connect(session: State<'_, Session>) -> Result<LaunchInfo, CommandError> {
    session.connect().await
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command(async)]
fn open_url(session: State<'_, Session>, url: &str) -> Result<(), CommandError> {
    Ok(session.core().open_url(url)?)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
fn quit_now(session: State<'_, Session>) {
    session.quit_now();
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "tauri::command extracts State by value"
)]
#[tauri::command]
fn perf_report(session: State<'_, Session>, action: &str, ms: f64, budget: f64) {
    session.perf_report(action, ms, budget);
}

pub fn handler<R: Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        connect,
        open_url,
        quit_now,
        perf_report,
        reads::get_app_state,
        reads::get_account_summary,
        reads::get_list,
        reads::watch_listing,
        reads::unwatch_listing,
        reads::more_results,
        reads::get_conversation,
        reads::close_conversation,
        reads::fetch_rows,
        reads::get_bodies,
        reads::autocomplete,
        reads::snooze_options,
        reads::sender_threads,
        mail::modify_threads,
        mail::create_label,
        mail::undo,
        mail::unsubscribe,
        mail::block,
        mail::blocked_senders,
        mail::unblock,
        mail::open_attachment,
        drafts::open_draft,
        drafts::get_draft,
        drafts::save_draft,
        drafts::close_composer,
        drafts::send_draft,
        drafts::discard_draft,
        drafts::add_attachment,
        drafts::close_toast,
        settings::ack_notice,
        settings::set_setting,
        settings::pin_split,
        settings::save_splits,
        settings::add_account,
        settings::sign_in_again,
        settings::remove_account,
    ]
}
