#![expect(
    clippy::expect_used,
    reason = "IPC contract test fails via expect when command bindings or handlers diverge"
)]

use std::collections::HashSet;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use supermonkey_lib::db::{NewMessage, with_write_tx};
use supermonkey_lib::engine::{Clock, Core, CoreConfig, CoreError, Notification, Platform};
use supermonkey_lib::gmail::{OAuthConfig, QuotaConfig};
use supermonkey_lib::host::commands;
use supermonkey_lib::host::session::{Host, Session};
use supermonkey_lib::model::ipc::{
    AppEvent, Command, CommandError, CommandReply, DraftFields, DraftSave, ListQuery, Setting,
    SplitInfo,
};
use supermonkey_lib::model::{
    AccountId, Addr, AttachmentId, DraftId, DraftKind, GmailMessageId, GmailThreadId, LabelId,
    LabelSet, MessageId, Millis, NoticeId, OutboxId, PinKind, SplitId, SplitKind, SystemLabel,
    ThreadId, UndoEntryId, View,
};
use tauri::http::HeaderMap;
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
use tauri::webview::InvokeRequest;

struct StubPlatform;

impl Platform for StubPlatform {
    fn open_url(&self, _url: &str) -> Result<(), CoreError> {
        Ok(())
    }

    fn open_file(&self, _path: &Path) -> Result<(), CoreError> {
        Ok(())
    }

    fn notify(&self, _notification: Notification) {}

    fn set_badge(&self, _count: u32) {}
}

struct StubHost;

impl Host for StubHost {
    fn show_window(&self) {}

    fn emit(&self, _event: AppEvent) {}

    fn exit(&self) {}
}

const fn command_variant_tag(cmd: &Command) -> &'static str {
    match cmd {
        Command::Connect {} => "connect",
        Command::GetAppState {} => "get_app_state",
        Command::GetAccountSummary { .. } => "get_account_summary",
        Command::GetList { .. } => "get_list",
        Command::WatchListing { .. } => "watch_listing",
        Command::UnwatchListing { .. } => "unwatch_listing",
        Command::MoreResults { .. } => "more_results",
        Command::GetConversation { .. } => "get_conversation",
        Command::CloseConversation { .. } => "close_conversation",
        Command::OpenDraft { .. } => "open_draft",
        Command::GetDraft { .. } => "get_draft",
        Command::FetchRows { .. } => "fetch_rows",
        Command::GetBodies { .. } => "get_bodies",
        Command::Autocomplete { .. } => "autocomplete",
        Command::SnoozeOptions { .. } => "snooze_options",
        Command::MarkDone { .. } => "mark_done",
        Command::ReturnToInbox { .. } => "return_to_inbox",
        Command::TrashThreads { .. } => "trash_threads",
        Command::SpamThreads { .. } => "spam_threads",
        Command::SnoozeThreads { .. } => "snooze_threads",
        Command::MarkRead { .. } => "mark_read",
        Command::MarkReadOnOpen { .. } => "mark_read_on_open",
        Command::MarkUnread { .. } => "mark_unread",
        Command::StarThreads { .. } => "star_threads",
        Command::UnstarThreads { .. } => "unstar_threads",
        Command::AddLabel { .. } => "add_label",
        Command::RemoveLabel { .. } => "remove_label",
        Command::RemoveFromView { .. } => "remove_from_view",
        Command::CreateLabel { .. } => "create_label",
        Command::Undo { .. } => "undo",
        Command::SaveDraft { .. } => "save_draft",
        Command::CloseComposer { .. } => "close_composer",
        Command::SendDraft { .. } => "send_draft",
        Command::DiscardDraft { .. } => "discard_draft",
        Command::CloseToast { .. } => "close_toast",
        Command::AckNotice { .. } => "ack_notice",
        Command::SetSetting { .. } => "set_setting",
        Command::PinSplit { .. } => "pin_split",
        Command::SaveSplits { .. } => "save_splits",
        Command::RemoveAccount { .. } => "remove_account",
        Command::AddAccount {} => "add_account",
        Command::SignInAgain { .. } => "sign_in_again",
        Command::AddAttachment { .. } => "add_attachment",
        Command::OpenAttachment { .. } => "open_attachment",
        Command::OpenUrl { .. } => "open_url",
        Command::Unsubscribe { .. } => "unsubscribe",
        Command::Block { .. } => "block",
        Command::BlockedSenders { .. } => "blocked_senders",
        Command::Unblock { .. } => "unblock",
        Command::SenderThreads { .. } => "sender_threads",
        Command::QuitNow {} => "quit_now",
        Command::PerfReport { .. } => "perf_report",
    }
}

fn seed_db(db_path: &Path) -> (AccountId, ThreadId, MessageId, SplitId) {
    with_write_tx(db_path, |tx| {
        let acct = tx.create_account("ana@acme.test", "Ana Ames")?;
        let tid = tx.place_thread(acct.id, &GmailThreadId("gt-1".to_owned()), None)?;
        let mut labels = LabelSet::new();
        labels.insert(SystemLabel::Inbox.label_id());
        labels.insert(SystemLabel::Unread.label_id());
        let mid = tx.upsert_message(
            acct.id,
            tid,
            &NewMessage {
                gmail_id: GmailMessageId("gm-1".to_owned()),
                date: Millis(1_700_000_000_000),
                from: Addr {
                    name: Some("Bob".to_owned()),
                    email: "bob@example.test".to_owned(),
                },
                to: vec![Addr::new("ana@acme.test")],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: "Hello".to_owned(),
                snippet: "Body snippet".to_owned(),
                message_id_hdr: None,
                in_reply_to: None,
                references: Vec::new(),
                is_list: false,
                is_draft: false,
                sm_draft_id: None,
                labels,
                has_attachments: Some(false),
            },
        )?;
        tx.derive_thread(tid)?;
        let split_id = tx.read().splits(acct.id)?[0].id;
        Ok((acct.id, tid, mid, split_id))
    })
    .expect("seed local test database")
}

#[expect(
    clippy::too_many_lines,
    reason = "single table exercises every IPC Command variant against the real Tauri handler"
)]
fn sample_commands(
    account: AccountId,
    thread: ThreadId,
    message: MessageId,
    split: SplitId,
) -> Vec<(Command, bool)> {
    let draft = DraftId("ipc-draft-1".to_owned());
    let list_key = ListQuery::View {
        account,
        view: View::Inbox,
    };
    let label = LabelId("local-work".to_owned());
    vec![
        (Command::Connect {}, true),
        (Command::GetAppState {}, true),
        (Command::GetAccountSummary { account }, true),
        (
            Command::GetList {
                key: list_key.clone(),
            },
            true,
        ),
        (
            Command::WatchListing {
                key: list_key.clone(),
            },
            true,
        ),
        (
            Command::MoreResults {
                key: list_key.clone(),
            },
            true,
        ),
        (Command::UnwatchListing { key: list_key }, true),
        (
            Command::GetConversation {
                thread,
                trash_mode: false,
                open: true,
            },
            true,
        ),
        (Command::CloseConversation { thread, open: true }, true),
        (
            Command::FetchRows {
                drafts: false,
                keys: vec![thread.0.to_string()],
            },
            true,
        ),
        (Command::GetBodies { ids: vec![message] }, true),
        (
            Command::Autocomplete {
                account,
                query: "bob".to_owned(),
            },
            true,
        ),
        (
            Command::SnoozeOptions {
                text: "tomorrow".to_owned(),
            },
            true,
        ),
        (Command::SenderThreads { account, thread }, true),
        (
            Command::SaveDraft {
                draft: draft.clone(),
                save: DraftSave::Create {
                    account,
                    kind: DraftKind::New,
                    reply_all: false,
                    thread: None,
                    target: None,
                    started_on_latest: false,
                },
            },
            true,
        ),
        (
            Command::OpenDraft {
                draft: draft.clone(),
            },
            true,
        ),
        (
            Command::GetDraft {
                draft: draft.clone(),
            },
            true,
        ),
        (
            Command::AddAttachment {
                draft: draft.clone(),
                filename: "note.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                data: STANDARD.encode(b"hello"),
            },
            true,
        ),
        (
            Command::SaveDraft {
                draft: draft.clone(),
                save: DraftSave::Update {
                    fields: DraftFields {
                        from: None,
                        to: vec![Addr::new("bob@example.test")],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: "Hi".to_owned(),
                        body_html: "<p>Hello</p>".to_owned(),
                        attachments: Vec::new(),
                    },
                    seen_attachments: Vec::new(),
                },
            },
            true,
        ),
        (
            Command::CloseComposer {
                draft: draft.clone(),
            },
            true,
        ),
        (
            Command::SendDraft {
                draft: draft.clone(),
            },
            true,
        ),
        (Command::DiscardDraft { draft }, true),
        (
            Command::CloseToast {
                outbox: OutboxId(1),
            },
            true,
        ),
        (
            Command::StarThreads {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::UnstarThreads {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (Command::MarkReadOnOpen { account, thread }, true),
        (
            Command::MarkUnread {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::MarkRead {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::CreateLabel {
                account,
                id: label.clone(),
                name: "Work".to_owned(),
                threads: Vec::new(),
            },
            true,
        ),
        (
            Command::AddLabel {
                account,
                threads: vec![thread],
                label: label.clone(),
            },
            true,
        ),
        (
            Command::RemoveLabel {
                account,
                threads: vec![thread],
                label,
            },
            true,
        ),
        (
            Command::RemoveFromView {
                account,
                threads: vec![thread],
                view: View::Starred,
            },
            true,
        ),
        (
            Command::SnoozeThreads {
                account,
                threads: vec![thread],
                until: Millis(1_800_000_000_000),
            },
            true,
        ),
        (
            Command::MarkDone {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::TrashThreads {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::SpamThreads {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::ReturnToInbox {
                account,
                threads: vec![thread],
            },
            true,
        ),
        (
            Command::Undo {
                account,
                entry: Some(UndoEntryId(1)),
            },
            true,
        ),
        (
            Command::AckNotice {
                notice: NoticeId(1),
            },
            true,
        ),
        (
            Command::SetSetting {
                setting: Setting::RemoteImages { on: false },
            },
            true,
        ),
        (
            Command::PinSplit {
                account,
                kind: PinKind::Sender,
                value: "bob@example.test".to_owned(),
                split,
            },
            true,
        ),
        (
            Command::SaveSplits {
                account,
                splits: vec![SplitInfo {
                    id: split,
                    name: "Important".to_owned(),
                    kind: SplitKind::Important,
                    query: String::new(),
                    enabled: true,
                    hide_when_empty: true,
                }],
                deleted: Vec::new(),
            },
            true,
        ),
        (
            Command::OpenUrl {
                url: "https://example.org".to_owned(),
            },
            true,
        ),
        (
            Command::PerfReport {
                action: "triage".to_owned(),
                ms: 4.5,
                budget: 50.0,
            },
            true,
        ),
        (
            Command::OpenAttachment {
                attachment: AttachmentId(999),
            },
            false,
        ),
        (Command::Unsubscribe { account, thread }, false),
        (
            Command::Block {
                account,
                thread,
                domain: false,
            },
            false,
        ),
        (Command::BlockedSenders { account }, false),
        (
            Command::Unblock {
                account,
                id: "filter-1".to_owned(),
            },
            false,
        ),
        (Command::AddAccount {}, false),
        (Command::SignInAgain { account }, false),
        (Command::RemoveAccount { account }, true),
        (Command::QuitNow {}, true),
    ]
}

fn assert_command_ipc(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &Command,
    expect_ok: bool,
) -> &'static str {
    let tag = command_variant_tag(cmd);
    let serialized = serde_json::to_value(cmd).expect("serialize Command");
    let name = serialized["command"]
        .as_str()
        .expect("command tag string")
        .to_owned();
    let args = serialized["args"].clone();

    let parsed = Command::parse(&name, args.clone());
    assert!(
        parsed.is_ok(),
        "Command::parse failed for {name}: {parsed:?}"
    );
    if let Ok(parsed) = parsed {
        assert_eq!(
            command_variant_tag(&parsed),
            tag,
            "Command::parse round-tripped {name}"
        );
    }

    let response = get_ipc_response(
        webview,
        InvokeRequest {
            cmd: name.clone(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: "tauri://localhost".parse().expect("valid tauri url"),
            body: InvokeBody::Json(args),
            headers: HeaderMap::default(),
            invoke_key: INVOKE_KEY.to_owned(),
        },
    );

    match response {
        Ok(body) => {
            let raw: Result<serde_json::Value, _> = body.deserialize();
            assert!(raw.is_ok(), "deserialize raw reply for {name}: {raw:?}");
            if let Ok(raw) = raw {
                let envelope = serde_json::json!({
                    "command": name,
                    "reply": raw,
                });
                let typed: Result<CommandReply, _> = serde_json::from_value(envelope);
                assert!(
                    typed.is_ok(),
                    "tauri command {name} reply did not match CommandReply: {typed:?}"
                );
            }
        }
        Err(err_val) => {
            let parsed_err: Result<CommandError, _> = serde_json::from_value(err_val.clone());
            assert!(
                parsed_err.is_ok(),
                "tauri command {name} rejected args or returned non-CommandError ({err_val}): {parsed_err:?}"
            );
            assert!(
                !expect_ok,
                "expected {name} to succeed, got CommandError: {parsed_err:?}"
            );
        }
    }
    tag
}

#[test]
fn tauri_handler_accepts_every_command_wire_shape_and_returns_typed_replies() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let (account, thread, message, split) = seed_db(&dir.path().join("mail.db"));

    let config = CoreConfig {
        data_dir: dir.path().to_path_buf(),
        gmail_base_url: "http://127.0.0.1:1".to_owned(),
        oauth: OAuthConfig::google("", ""),
        quota: QuotaConfig::default(),
        clock: Clock::system(),
    };

    let session = tauri::async_runtime::block_on(async {
        let core = Core::open(config, Box::new(StubPlatform)).expect("open core");
        Session::new(core, Box::new(StubHost))
    });

    let app = mock_builder()
        .manage(session.clone())
        .invoke_handler(commands::handler())
        .build(mock_context(noop_assets()))
        .expect("build mock tauri app");
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .expect("create mock main webview");

    let mut covered = HashSet::new();
    for (cmd, expect_ok) in sample_commands(account, thread, message, split) {
        covered.insert(assert_command_ipc(&webview, &cmd, expect_ok));
    }

    assert_eq!(
        covered.len(),
        52,
        "IPC contract test must cover all 52 Command variants"
    );

    tauri::async_runtime::block_on(session.wait_exited());
}
