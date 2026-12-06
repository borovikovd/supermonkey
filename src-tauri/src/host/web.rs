use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, HOST,
    ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_core::Stream;
use futures_util::stream;
use parking_lot::RwLock;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::engine::CoreError;
use crate::model::ipc::{AppEvent, Command, CommandError, DbChanged};

use super::session::Session;

const SSE_BUFFER: usize = 512;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct SseFrame {
    pub name: String,
    pub data: String,
}

#[derive(Clone)]
pub struct WebEvents {
    tx: broadcast::Sender<SseFrame>,
}

impl std::fmt::Debug for WebEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebEvents").finish_non_exhaustive()
    }
}

impl Default for WebEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl WebEvents {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(SSE_BUFFER);
        Self { tx }
    }

    pub fn emit(&self, event: AppEvent) {
        if let Ok((name, payload)) = event.parts()
            && let Ok(data) = serde_json::to_string(&payload)
        {
            let _receivers = self.tx.send(SseFrame { name, data }).ok();
        }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<SseFrame> {
        self.tx.subscribe()
    }
}

#[derive(Clone)]
pub struct BridgeState {
    session: Arc<RwLock<Option<Session>>>,
    events: WebEvents,
    allowed_origins: Arc<[String]>,
}

impl std::fmt::Debug for BridgeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeState")
            .field("allowed_origins", &self.allowed_origins)
            .finish_non_exhaustive()
    }
}

impl BridgeState {
    #[must_use]
    pub fn new(session: Option<Session>, events: WebEvents, allowed_origins: Vec<String>) -> Self {
        Self {
            session: Arc::new(RwLock::new(session)),
            events,
            allowed_origins: Arc::from(allowed_origins),
        }
    }

    pub fn set_session(&self, session: Option<Session>) {
        *self.session.write() = session;
    }

    #[must_use]
    pub fn session(&self) -> Option<Session> {
        self.session.read().clone()
    }
}

pub fn router(state: BridgeState) -> Router {
    let guard_origins = Arc::clone(&state.allowed_origins);
    Router::new()
        .route("/events", get(sse_events))
        .route("/invoke/{command}", post(invoke_command))
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn(move |req, next| {
            guard_request(Arc::clone(&guard_origins), req, next)
        }))
}

async fn sse_events(
    State(state): State<BridgeState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = stream::unfold((rx, false), |(mut rx, sent_ready)| async move {
        if !sent_ready {
            return Some((Ok(Event::default().comment("ready")), (rx, true)));
        }
        loop {
            match rx.recv().await {
                Ok(SseFrame { name, data }) => {
                    return Some((Ok(Event::default().event(name).data(data)), (rx, true)));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let resync = AppEvent::DbChanged(DbChanged {
                        app: true,
                        all_threads: true,
                        all_drafts: true,
                        ..DbChanged::default()
                    });
                    if let Ok((name, payload)) = resync.parts()
                        && let Ok(data) = serde_json::to_string(&payload)
                    {
                        return Some((Ok(Event::default().event(name).data(data)), (rx, true)));
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn invoke_command(
    State(state): State<BridgeState>,
    Path(command): Path<String>,
    Json(args): Json<Value>,
) -> Response {
    let Some(session) = state.session() else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json("app is not running")).into_response();
    };
    match dispatch_json(&session, &command, args).await {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(err)).into_response(),
    }
}

fn encode<T: Serialize>(value: T) -> Result<Value, CommandError> {
    serde_json::to_value(value)
        .map_err(|err| CoreError::internal(err.to_string()).into_command_error())
}

fn map_core<T: Serialize>(res: Result<T, CoreError>) -> Result<Value, CommandError> {
    encode(res?)
}

#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "maps web bridge JSON commands onto typed Session and Core methods"
)]
async fn dispatch_json(session: &Session, name: &str, args: Value) -> Result<Value, CommandError> {
    let cmd = Command::parse(name, args)?;
    let core = session.core();
    match cmd {
        Command::Connect {} => encode(session.connect().await?),
        Command::GetAppState {} => map_core(core.get_app_state().await),
        Command::GetAccountSummary { account } => map_core(core.get_account_summary(account).await),
        Command::GetList { key } => map_core(core.get_list(key).await),
        Command::WatchListing { key } => {
            core.watch_listing(key);
            encode(())
        }
        Command::UnwatchListing { key } => {
            core.unwatch_listing(&key);
            encode(())
        }
        Command::MoreResults { key } => {
            core.more_results(&key);
            encode(())
        }
        Command::GetConversation {
            thread,
            trash_mode,
            open,
        } => map_core(core.get_conversation(thread, trash_mode, open).await),
        Command::CloseConversation { thread, open } => {
            core.close_conversation(thread, open);
            encode(())
        }
        Command::OpenDraft { draft } => map_core(core.open_draft(draft).await),
        Command::GetDraft { draft } => map_core(core.get_draft(draft).await),
        Command::FetchRows { drafts, keys } => map_core(core.fetch_rows(drafts, keys).await),
        Command::GetBodies { ids } => map_core(core.get_bodies(ids).await),
        Command::Autocomplete { account, query } => {
            map_core(core.autocomplete(account, query).await)
        }
        Command::SnoozeOptions { text } => encode(core.snooze_options(&text)),
        Command::MarkDone { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::MarkDone)
                .await,
        ),
        Command::ReturnToInbox { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::ReturnToInbox)
                .await,
        ),
        Command::TrashThreads { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::Trash)
                .await,
        ),
        Command::SpamThreads { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::Spam)
                .await,
        ),
        Command::SnoozeThreads {
            account,
            threads,
            until,
        } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::Snooze(until))
                .await,
        ),
        Command::MarkRead { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::MarkRead)
                .await,
        ),
        Command::MarkReadOnOpen { account, thread } => map_core(
            core.apply_thread_action(
                account,
                vec![thread],
                crate::model::ThreadAction::MarkReadOnOpen,
            )
            .await,
        ),
        Command::MarkUnread { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::MarkUnread)
                .await,
        ),
        Command::StarThreads { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::Star)
                .await,
        ),
        Command::UnstarThreads { account, threads } => map_core(
            core.apply_thread_action(account, threads, crate::model::ThreadAction::Unstar)
                .await,
        ),
        Command::AddLabel {
            account,
            threads,
            label,
        } => map_core(
            core.apply_thread_action(
                account,
                threads,
                crate::model::ThreadAction::AddLabel(label),
            )
            .await,
        ),
        Command::RemoveLabel {
            account,
            threads,
            label,
        } => map_core(
            core.apply_thread_action(
                account,
                threads,
                crate::model::ThreadAction::RemoveLabel(label),
            )
            .await,
        ),
        Command::RemoveFromView {
            account,
            threads,
            view,
        } => map_core(
            core.apply_thread_action(
                account,
                threads,
                crate::model::ThreadAction::RemoveFromView(view),
            )
            .await,
        ),
        Command::CreateLabel {
            account,
            id,
            name,
            threads,
        } => map_core(core.create_label(account, id, name, threads).await),
        Command::Undo { account, entry } => map_core(core.undo(account, entry).await),
        Command::SaveDraft { draft, save } => map_core(core.save_draft(draft, save).await),
        Command::CloseComposer { draft } => map_core(core.close_composer(draft).await),
        Command::SendDraft { draft } => map_core(core.send_draft(draft).await),
        Command::DiscardDraft { draft } => map_core(core.discard_draft(draft).await),
        Command::CloseToast { outbox } => map_core(core.close_toast(outbox).await),
        Command::AckNotice { notice } => map_core(core.ack_notice(notice).await),
        Command::SetSetting { setting } => map_core(core.set_setting(setting).await),
        Command::PinSplit {
            account,
            kind,
            value,
            split,
        } => map_core(core.pin_split(account, kind, value, split).await),
        Command::SaveSplits {
            account,
            splits,
            deleted,
        } => map_core(core.save_splits(account, splits, deleted).await),
        Command::RemoveAccount { account } => map_core(core.remove_account(account).await),
        Command::AddAccount {} => map_core(core.add_account().await),
        Command::SignInAgain { account } => map_core(core.sign_in_again(account).await),
        Command::AddAttachment {
            draft,
            filename,
            mime_type,
            data,
        } => map_core(core.add_attachment(draft, filename, mime_type, data).await),
        Command::OpenAttachment { attachment } => map_core(core.open_attachment(attachment).await),
        Command::OpenUrl { url } => map_core(core.open_url(&url)),
        Command::Unsubscribe { account, thread } => {
            map_core(core.unsubscribe(account, thread).await)
        }
        Command::Block {
            account,
            thread,
            domain,
        } => map_core(core.block(account, thread, domain).await),
        Command::BlockedSenders { account } => map_core(core.blocked_senders(account).await),
        Command::Unblock { account, id } => map_core(core.unblock(account, &id).await),
        Command::SenderThreads { account, thread } => {
            map_core(core.sender_threads(account, thread).await)
        }
        Command::QuitNow {} => {
            session.quit_now();
            encode(())
        }
        Command::PerfReport { action, ms, budget } => {
            session.perf_report(&action, ms, budget);
            encode(())
        }
    }
}

async fn guard_request(allowed_origins: Arc<[String]>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !is_loopback_host(headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !is_allowed_fetch_site(headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(origin) = check_origin(headers, &allowed_origins) else {
        return StatusCode::FORBIDDEN.into_response();
    };

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors(resp.headers_mut(), origin);
        return resp;
    }

    let mut resp = next.run(req).await;
    apply_cors(resp.headers_mut(), origin);
    resp
}

fn apply_cors(headers: &mut HeaderMap, origin: Option<HeaderValue>) {
    if let Some(val) = origin {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type"),
        );
        headers.insert(VARY, HeaderValue::from_static("Origin"));
    }
}

fn is_loopback_host(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = if let Some(rest) = raw.strip_prefix('[') {
        rest.split_once(']').map_or("", |(h, _)| h)
    } else {
        raw.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn is_allowed_fetch_site(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) else {
        return true;
    };
    matches!(raw, "same-origin" | "same-site" | "none")
}

fn check_origin(headers: &HeaderMap, allowed: &[String]) -> Result<Option<HeaderValue>, ()> {
    let Some(val) = headers.get(ORIGIN) else {
        return Ok(None);
    };
    let Ok(raw) = val.to_str() else {
        return Ok(None);
    };
    if allowed.iter().any(|a| a == raw) {
        return Ok(Some(val.clone()));
    }
    if let Some(host_hdr) = headers.get(HOST).and_then(|v| v.to_str().ok())
        && raw.strip_prefix("http://") == Some(host_hdr)
    {
        return Ok(Some(val.clone()));
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies host, origin, Sec-Fetch-Site, CORS preflight, and loopback pass-through"
    )]
    async fn bridge_rejects_non_loopback_hosts_and_foreign_origins() {
        let state = BridgeState::new(
            None,
            WebEvents::new(),
            vec!["http://localhost:5173".to_owned()],
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ok = axum::serve(listener, router(state)).await.is_ok();
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/invoke/connect");

        let r = client
            .post(&url)
            .header("host", "evil.test:1430")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        let r = client
            .post(&url)
            .header("origin", "https://evil.test")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        let r = client
            .post(&url)
            .header("origin", "http://localhost.evil.test")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        let r = client
            .post(&url)
            .header("sec-fetch-site", "cross-site")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        let r = client
            .request(Method::OPTIONS, &url)
            .header("origin", "http://localhost:5173")
            .header("sec-fetch-site", "same-site")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            r.headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("http://localhost:5173")
        );

        let r = client
            .post(&url)
            .header("origin", format!("http://{addr}"))
            .header("sec-fetch-site", "same-origin")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);

        server.abort();
    }
}
