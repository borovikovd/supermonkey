use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use supermonkey_lib::db::{NewMessage, Priority as StorePriority, StoreError};
use supermonkey_lib::engine::{
    ChangeSink, Clock, Core, CoreConfig, CoreError, Notification, Platform,
};
use supermonkey_lib::gmail::{OAuthConfig, QuotaConfig};
use supermonkey_lib::host::session::{Host, Session};
use supermonkey_lib::model::ipc::{AppEvent, DbChanged, ErrorKind, SplitInfo};
use supermonkey_lib::model::{AccountId, Addr, Millis, SplitId, SystemLabel, ThreadAction};

#[derive(Default)]
struct TestPlatform {
    opened_urls: Mutex<Vec<String>>,
    notifications: Mutex<Vec<Notification>>,
    badge: Mutex<u32>,
}

impl Platform for TestPlatform {
    fn open_url(&self, url: &str) -> Result<(), CoreError> {
        self.opened_urls.lock().push(url.to_owned());
        Ok(())
    }

    fn open_file(&self, _path: &Path) -> Result<(), CoreError> {
        Ok(())
    }

    fn notify(&self, notification: Notification) {
        self.notifications.lock().push(notification);
    }

    fn set_badge(&self, count: u32) {
        *self.badge.lock() = count;
    }
}

async fn open_core_in(data_dir: &Path, start: Millis) -> (Arc<Core>, Arc<Mutex<Vec<DbChanged>>>) {
    let cfg = CoreConfig {
        data_dir: data_dir.to_path_buf(),
        gmail_base_url: "http://127.0.0.1:9".to_owned(),
        oauth: OAuthConfig::google("cid", "csec"),
        quota: QuotaConfig::default(),
        clock: Clock::manual(start),
    };
    let platform = Box::new(TestPlatform::default());
    let core = Core::open(cfg, platform).unwrap();
    let changes: Arc<Mutex<Vec<DbChanged>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_changes = Arc::clone(&changes);
    core.set_change_sink(Some(ChangeSink::new(move |msg| {
        sink_changes.lock().push(msg);
    })));
    core.start().await.unwrap();
    (core, changes)
}

async fn open_test_core(
    start: Millis,
) -> (tempfile::TempDir, Arc<Core>, Arc<Mutex<Vec<DbChanged>>>) {
    let dir = tempfile::tempdir().unwrap();
    let (core, changes) = open_core_in(dir.path(), start).await;
    (dir, core, changes)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies split rule validation error, DbChanged events, and snooze wake end-to-end"
)]
async fn invalid_split_error_and_snooze_wake_work() {
    let (_dir, core, changes) = open_test_core(Millis(1_000_000)).await;

    let (acct_id, tid) = core
        .writer()
        .call(StorePriority::Ui, |tx, _state| {
            let acct = tx.create_account("ana@acme.test", "Ana")?;
            let tid = tx.place_thread(
                acct.id,
                &supermonkey_lib::model::GmailThreadId("gt1".to_owned()),
                None,
            )?;
            tx.upsert_message(
                acct.id,
                tid,
                &NewMessage {
                    gmail_id: supermonkey_lib::model::GmailMessageId("gm1".to_owned()),
                    date: Millis(900_000),
                    from: Addr::named("Bob", "bob@x.test"),
                    to: vec![Addr::new("ana@acme.test")],
                    cc: vec![],
                    bcc: vec![],
                    reply_to: vec![],
                    subject: "Hello".to_owned(),
                    snippet: "Body".to_owned(),
                    message_id_hdr: Some("<m1@x.test>".to_owned()),
                    in_reply_to: None,
                    references: vec![],
                    is_list: false,
                    is_draft: false,
                    sm_draft_id: None,
                    labels: [
                        SystemLabel::Inbox.label_id(),
                        SystemLabel::Unread.label_id(),
                    ]
                    .into_iter()
                    .collect(),
                    has_attachments: Some(false),
                },
            )?;
            tx.derive_thread(tid)?;
            Ok::<_, StoreError>((acct.id, tid))
        })
        .await
        .unwrap();

    let err = core
        .save_splits(
            acct_id,
            vec![SplitInfo {
                id: SplitId(99),
                name: "Bad".to_owned(),
                kind: supermonkey_lib::model::SplitKind::Custom,
                query: "from:bob -venue".to_owned(),
                enabled: true,
                hide_when_empty: false,
            }],
            vec![],
        )
        .await
        .expect_err("invalid split rule returns error")
        .into_command_error();
    assert_eq!(err.kind, ErrorKind::SplitRule);
    assert_eq!(err.split, Some(SplitId(99)));
    assert_eq!(err.message, "-venue isn't supported in split rules");

    let outcome = core
        .apply_thread_action(acct_id, vec![tid], ThreadAction::Snooze(Millis(1_060_000)))
        .await
        .unwrap();
    assert!(
        outcome.undo.is_some(),
        "undoable snooze records an undo entry"
    );
    assert!(
        changes
            .lock()
            .last()
            .is_some_and(|c| c.threads.contains(&tid)),
        "modify emits DbChanged referencing snoozed thread"
    );

    let row = core
        .read_pool()
        .with(|db| db.thread_row(tid))
        .unwrap()
        .unwrap();
    assert!(!row.in_inbox, "snooze removes thread from inbox");
    assert_eq!(row.snooze_until, Some(Millis(1_060_000)));

    assert_eq!(core.clock().advance(60_000), Millis(1_060_000));
    assert!(
        core.wait_idle(Duration::from_secs(2)).await,
        "core settles after snooze wake"
    );
    let after = core
        .read_pool()
        .with(|db| db.thread_row(tid))
        .unwrap()
        .unwrap();
    assert!(after.in_inbox, "due snooze returns thread to inbox");
    assert_eq!(after.snooze_until, None);

    core.stop().await;
}

#[tokio::test]
async fn failed_commit_and_panicking_job_leave_core_consistent_and_idle() {
    let (_dir, core, _changes) = open_test_core(Millis(2_500_000)).await;

    let failed = core
        .writer()
        .call(StorePriority::Ui, |tx, _state| {
            let _acct: AccountId = tx.create_account("ghost@acme.test", "Ghost")?.id;
            tx.fail_commit();
            Ok::<_, StoreError>(())
        })
        .await;
    assert!(failed.is_err(), "injected commit failure returns error");

    let panicked: Result<(), StoreError> = core
        .writer()
        .call(StorePriority::Sync, |_tx, _state| panic!("writer boom"))
        .await;
    assert!(
        matches!(panicked, Err(StoreError::JobPanicked(_))),
        "panicking writer job surfaces JobPanicked"
    );
    assert!(
        core.wait_idle(Duration::from_secs(2)).await,
        "core returns to idle after failed and panicking commits"
    );

    let app = core.get_app_state().await.unwrap();
    assert!(
        app.accounts.is_empty(),
        "rolled-back account never appears in app state"
    );
    core.stop().await;
}

struct TestHost {
    exited: Arc<std::sync::atomic::AtomicBool>,
}

impl Host for TestHost {
    fn show_window(&self) {}

    fn emit(&self, _event: AppEvent) {}

    fn exit(&self) {
        self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn session_focus_and_quit_work_from_non_tokio_thread() {
    let (_dir, core, _msgs) = open_test_core(Millis(3_000_000)).await;
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session = Session::new(
        core,
        Box::new(TestHost {
            exited: Arc::clone(&exited),
        }),
    );

    let s = session.clone();
    std::thread::spawn(move || {
        assert!(s.focus(true).is_none());
        s.request_quit();
    })
    .join()
    .unwrap();

    session.wait_exited().await;
    assert!(
        exited.load(std::sync::atomic::Ordering::SeqCst),
        "request_quit from a non-Tokio thread completes exit cleanly"
    );
    assert!(
        !session.on_exit_requested(),
        "already-exited session never prevents exit again"
    );
}

#[tokio::test]
async fn session_exit_requested_flushes_connected_client_and_never_wedges_after_exit() {
    struct RecordingHost {
        quit_requests: Arc<std::sync::atomic::AtomicUsize>,
        exited: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Host for RecordingHost {
        fn show_window(&self) {}

        fn emit(&self, event: AppEvent) {
            if matches!(event, AppEvent::QuitRequested) {
                self.quit_requests
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        fn exit(&self) {
            self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    let (_dir, core, _msgs) = open_test_core(Millis(3_000_000)).await;
    let quit_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session = Session::new(
        core,
        Box::new(RecordingHost {
            quit_requests: Arc::clone(&quit_requests),
            exited: Arc::clone(&exited),
        }),
    );

    let _ = session.connect().await.unwrap();
    assert!(
        session.on_exit_requested(),
        "connected session prevents immediate exit so frontend can flush"
    );
    assert_eq!(
        quit_requests.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "emits QuitRequested once"
    );
    assert!(
        !exited.load(std::sync::atomic::Ordering::SeqCst),
        "waits for frontend quit_now before exiting"
    );
    assert!(
        session.on_exit_requested(),
        "repeated ExitRequested while quitting still defers exit"
    );
    assert_eq!(
        quit_requests.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "does not emit duplicate QuitRequested"
    );

    session.quit_now();
    session.wait_exited().await;
    assert!(
        exited.load(std::sync::atomic::Ordering::SeqCst),
        "quit_now finishes graceful exit"
    );
    assert!(
        !session.on_exit_requested(),
        "after exit completes, ExitRequested is not prevented"
    );
}

#[tokio::test]
async fn session_deadlines_arm_synchronously_and_track_activity_on_wake() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingHost {
        shown: Arc<AtomicUsize>,
        exits: Arc<AtomicUsize>,
    }

    impl Host for CountingHost {
        fn show_window(&self) {
            self.shown.fetch_add(1, Ordering::SeqCst);
        }
        fn emit(&self, _event: AppEvent) {}
        fn exit(&self) {
            self.exits.fetch_add(1, Ordering::SeqCst);
        }
    }

    let (_dir, core, _msgs) = open_test_core(Millis(3_000_000)).await;
    let shown = Arc::new(AtomicUsize::new(0));
    let exits = Arc::new(AtomicUsize::new(0));
    let session = Session::new(
        Arc::clone(&core),
        Box::new(CountingHost {
            shown: Arc::clone(&shown),
            exits: Arc::clone(&exits),
        }),
    );

    // On a current_thread runtime, advancing before yielding forces the race
    // where the spawned show-deadline task has not polled yet.
    assert_eq!(core.clock().advance(4_999), Millis(3_004_999));
    assert!(core.wait_idle(Duration::from_secs(2)).await);
    assert_eq!(shown.load(Ordering::SeqCst), 0);

    assert_eq!(core.clock().advance(1), Millis(3_005_000));
    assert!(
        core.activity().busy_count() >= 1,
        "waking show deadline must hold activity busy until show_window finishes"
    );
    assert!(core.wait_idle(Duration::from_secs(2)).await);
    assert_eq!(shown.load(Ordering::SeqCst), 1);

    let _ = session.connect().await.unwrap();
    assert!(session.on_exit_requested());
    // Force the same pre-poll race on the quit deadline.
    assert_eq!(core.clock().advance(9_999), Millis(3_014_999));
    assert!(core.wait_idle(Duration::from_secs(2)).await);
    assert_eq!(exits.load(Ordering::SeqCst), 0);

    assert_eq!(core.clock().advance(1), Millis(3_015_000));
    assert!(core.wait_idle(Duration::from_secs(2)).await);
    assert_eq!(exits.load(Ordering::SeqCst), 1);
}

struct ChaosRng(u64);

impl ChaosRng {
    const fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick(&mut self, len: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(len.max(1)).unwrap_or(1)).unwrap_or(0)
    }
}

#[derive(Default)]
struct ChaosStats {
    offline_actions: usize,
    drafts_created: usize,
    drafts_sent: usize,
    drafts_discarded: usize,
    attachments_added: usize,
    remote_deletes: usize,
    faults_injected: usize,
    restarts: usize,
    held_races: usize,
}

impl ChaosStats {
    fn merge(&mut self, other: &Self) {
        self.offline_actions += other.offline_actions;
        self.drafts_created += other.drafts_created;
        self.drafts_sent += other.drafts_sent;
        self.drafts_discarded += other.drafts_discarded;
        self.attachments_added += other.attachments_added;
        self.remote_deletes += other.remote_deletes;
        self.faults_injected += other.faults_injected;
        self.restarts += other.restarts;
        self.held_races += other.held_races;
    }
}

struct ChaosEnv {
    dir: tempfile::TempDir,
    fake: sm_fake_gmail::FakeGmail,
    user: sm_fake_gmail::FakeUser,
    account: AccountId,
    core: Arc<Core>,
    offline: bool,
    protected_msg_id: String,
    drafts: Vec<supermonkey_lib::model::DraftId>,
    draft_seq: usize,
    stats: ChaosStats,
}

impl ChaosEnv {
    fn config(data_dir: &Path, fake: &sm_fake_gmail::FakeGmail, clock: Clock) -> CoreConfig {
        CoreConfig {
            data_dir: data_dir.to_path_buf(),
            gmail_base_url: fake.base_url(),
            oauth: OAuthConfig {
                client_id: "chaos-client".to_owned(),
                client_secret: "chaos-secret".to_owned(),
                auth_url: fake.auth_url(),
                token_url: fake.token_url(),
                revoke_url: fake.revoke_url(),
            },
            quota: QuotaConfig::for_budget(supermonkey_lib::gmail::Units(60_000)),
            clock,
        }
    }

    async fn open_core(
        data_dir: &Path,
        fake: &sm_fake_gmail::FakeGmail,
        now: Millis,
    ) -> Result<Arc<Core>, CoreError> {
        Self::open_core_with_clock(data_dir, fake, Clock::manual(now)).await
    }

    async fn open_core_with_clock(
        data_dir: &Path,
        fake: &sm_fake_gmail::FakeGmail,
        clock: Clock,
    ) -> Result<Arc<Core>, CoreError> {
        let core = Core::open(
            Self::config(data_dir, fake, clock),
            Box::new(TestPlatform::default()),
        )?;
        core.start().await?;
        Ok(core)
    }

    fn seed_messages(user: &sm_fake_gmail::FakeUser, base_ms: i64) -> sm_fake_gmail::AddedMessage {
        let mut att_msg = sm_fake_gmail::NewMessage::inbox(
            "Carol <carol@x.test>",
            "With PDF",
            "Check the attached file.",
        );
        att_msg.internal_date = Some(u64::try_from(base_ms - 10_000).unwrap_or(0));
        att_msg.attachments.push(sm_fake_gmail::NewAttachment {
            filename: "plan.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            data: b"%PDF-1.4".to_vec(),
            content_id: None,
            inline: false,
            served_inline: false,
        });
        let att_added = user.add_message(att_msg);
        for i in 0..4_i64 {
            let mut m = sm_fake_gmail::NewMessage::inbox(
                "Bob <bob@x.test>",
                &format!("Seed {i}"),
                "Seed body.",
            );
            m.internal_date = Some(u64::try_from(base_ms - i * 1_000).unwrap_or(0));
            drop(user.add_message(m));
        }
        att_added
    }

    async fn seed() -> Result<(Self, sm_fake_gmail::AddedMessage), Box<dyn std::error::Error>> {
        use supermonkey_lib::db::with_write_tx;
        use supermonkey_lib::gmail::{RefreshToken, TokenFile};

        let dir = tempfile::tempdir()?;
        let base_ms = 1_762_000_000_000_i64;
        let clock = Clock::manual(Millis(base_ms));
        let fake = sm_fake_gmail::FakeGmail::start();
        let fake_clock = clock.clone();
        fake.set_clock(move || u64::try_from(fake_clock.now().0).unwrap_or(0));
        let user = fake.add_user("ana@acme.test");
        user.set_display_name("Ana");
        let att_added = Self::seed_messages(&user, base_ms);

        TokenFile::new(dir.path().join("tokens.json"))
            .store(user.email(), RefreshToken::new(user.refresh_token()))?;
        let account = with_write_tx(&dir.path().join("mail.db"), |tx| {
            Ok::<_, StoreError>(tx.create_account("ana@acme.test", "Ana")?.id)
        })?;
        let core = Self::open_core_with_clock(dir.path(), &fake, clock).await?;
        assert!(
            core.wait_idle(Duration::from_secs(10)).await,
            "initial sync settles"
        );
        let protected_msg_id = att_added.id.clone();
        Ok((
            Self {
                dir,
                fake,
                user,
                account,
                core,
                offline: false,
                protected_msg_id,
                drafts: Vec::new(),
                draft_seq: 0,
                stats: ChaosStats::default(),
            },
            att_added,
        ))
    }

    async fn settle(&mut self) {
        self.fake.clear_faults();
        self.offline = false;
        self.fake.set_offline(false).await;
        self.core.probe_network().await;
        for _ in 0..4 {
            let now = self.core.clock().advance(7_200_000);
            assert!(now.0 > 0, "manual clock advances monotonically");
            self.core.wake_retrying();
            self.core.poll_all();
            assert!(
                self.core.wait_idle(Duration::from_secs(10)).await,
                "chaos core must settle cleanly"
            );
        }
    }

    async fn run_step(
        &mut self,
        rng: &mut ChaosRng,
        step: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let threads = self
            .core
            .read_pool()
            .with(|db| db.thread_sync_states(self.account))?;
        match rng.pick(11) {
            0 | 1 if !threads.is_empty() => {
                let count = 1 + rng.pick(threads.len().min(3));
                let mut picked = Vec::with_capacity(count);
                for _ in 0..count {
                    let tid = threads[rng.pick(threads.len())].id;
                    if !picked.contains(&tid) {
                        picked.push(tid);
                    }
                }
                let action = random_thread_action(rng, self.core.clock().now());
                let _ = self
                    .core
                    .apply_thread_action(self.account, picked, action)
                    .await?;
                if self.offline {
                    self.stats.offline_actions += 1;
                }
            }
            2 => {
                let top_undo = self
                    .core
                    .read_pool()
                    .with(|db| db.undo_entries(self.account))?
                    .into_iter()
                    .next();
                if let Some(entry) = top_undo {
                    let _reopen = self.core.undo(self.account, Some(entry.id)).await?;
                    if self.offline {
                        self.stats.offline_actions += 1;
                    }
                }
            }
            3 | 4 => self.step_draft(rng).await?,
            5 => self.deliver_remote(step),
            6 => self.mutate_remote(rng),
            7 => self.inject_fault(rng),
            8 if !self.offline && !threads.is_empty() => self.run_held_race(rng, &threads).await?,
            _ => self.perturb_network_or_restart(rng).await?,
        }
        Ok(())
    }

    async fn run_held_race(
        &mut self,
        rng: &mut ChaosRng,
        threads: &[supermonkey_lib::db::ThreadSyncState],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let hold_id = self.fake.inject(
            sm_fake_gmail::Matcher::api("messages.batchModify").once(),
            sm_fake_gmail::Fault::Hold,
        );
        let tid = threads[rng.pick(threads.len())].id;
        let first_action = random_thread_action(rng, self.core.clock().now());
        let _ = self
            .core
            .apply_thread_action(self.account, vec![tid], first_action)
            .await?;

        let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
        while self.fake.held_by(hold_id) == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if self.fake.held_by(hold_id) > 0 {
            self.stats.held_races += 1;
            // Fire a conflicting local action + remote mutation while batchModify is mid-flight.
            let second_action = random_thread_action(rng, self.core.clock().now());
            let _ = self
                .core
                .apply_thread_action(self.account, vec![tid], second_action)
                .await?;
            self.mutate_remote(rng);
            let released = self.fake.release(hold_id, None);
            assert!(released > 0, "held batchModify must release cleanly");
        } else {
            self.fake.clear_faults();
        }
        Ok(())
    }

    async fn step_draft(&mut self, rng: &mut ChaosRng) -> Result<(), Box<dyn std::error::Error>> {
        if self.drafts.is_empty() || rng.pick(3) == 0 {
            self.create_chaos_draft(rng).await
        } else {
            self.mutate_chaos_draft(rng).await
        }
    }

    async fn create_chaos_draft(
        &mut self,
        rng: &mut ChaosRng,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;
        use supermonkey_lib::model::ipc::{DraftFields, DraftSave};
        use supermonkey_lib::model::{DraftId, DraftKind};

        self.draft_seq += 1;
        let draft_id = DraftId(format!("chaos-d-{}", self.draft_seq));
        self.core
            .save_draft(
                draft_id.clone(),
                DraftSave::Create {
                    account: self.account,
                    kind: DraftKind::New,
                    reply_all: false,
                    thread: None,
                    target: None,
                    started_on_latest: false,
                },
            )
            .await?;
        let fields = DraftFields {
            from: Some(Addr::named("Ana", "ana@acme.test")),
            to: vec![Addr::new("bob@x.test")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: format!("Chaos draft {}", self.draft_seq),
            body_html: format!("<p>Draft body {}</p>", self.draft_seq),
            attachments: Vec::new(),
        };
        let update = DraftSave::Update {
            fields,
            seen_attachments: Vec::new(),
        };
        if self.core.save_draft(draft_id.clone(), update).await.is_ok() {
            self.stats.drafts_created += 1;
            self.stats.offline_actions += usize::from(self.offline);
        }
        if rng.pick(2) == 0 {
            let name = format!("note-{}.txt", self.draft_seq);
            let data = STANDARD.encode(format!("hello {}", self.draft_seq));
            if self
                .core
                .add_attachment(draft_id.clone(), name, "text/plain".to_owned(), data)
                .await
                .is_ok()
            {
                self.stats.attachments_added += 1;
            }
        }
        self.drafts.push(draft_id);
        Ok(())
    }

    async fn mutate_chaos_draft(
        &mut self,
        rng: &mut ChaosRng,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use supermonkey_lib::model::ipc::{DraftFields, DraftSave};

        let idx = rng.pick(self.drafts.len());
        let draft_id = self.drafts[idx].clone();
        match rng.pick(5) {
            0 => {
                if let Some(rec) = self.core.read_pool().with(|db| db.draft(&draft_id))? {
                    let seen = rec.attachments.iter().map(|a| a.id.clone()).collect();
                    let fields = DraftFields {
                        from: rec.from,
                        to: vec![Addr::new("bob@x.test")],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: format!("Edited {}", rng.next_u64() % 1000),
                        body_html: format!("<p>Edited {}</p>", rng.next_u64() % 1000),
                        attachments: Vec::new(),
                    };
                    let _updated = self
                        .core
                        .save_draft(
                            draft_id,
                            DraftSave::Update {
                                fields,
                                seen_attachments: seen,
                            },
                        )
                        .await
                        .is_ok();
                }
            }
            1 => {
                if self.core.send_draft(draft_id).await.is_ok() {
                    self.stats.drafts_sent += 1;
                    if self.offline {
                        self.stats.offline_actions += 1;
                    }
                }
                self.drafts.remove(idx);
                if rng.pick(2) == 0 {
                    let now = self.core.clock().advance(12_000);
                    assert!(now.0 > 0);
                }
            }
            2 => {
                if self.core.discard_draft(draft_id).await.is_ok() {
                    self.stats.drafts_discarded += 1;
                }
                self.drafts.remove(idx);
            }
            3 => {
                let _closed = self.core.close_composer(draft_id).await.is_ok();
            }
            _ => self.mutate_remote_draft(rng),
        }
        Ok(())
    }

    fn mutate_remote_draft(&self, rng: &mut ChaosRng) {
        let remote_drafts = self.user.drafts();
        if let Some(d) = remote_drafts.get(rng.pick(remote_drafts.len().max(1))) {
            if rng.pick(2) == 0 {
                let _deleted = self.user.delete_draft(&d.id);
            } else {
                let edited = sm_fake_gmail::NewMessage::inbox(
                    "ana@acme.test",
                    "Remote edited draft",
                    "Edited on Gmail.",
                );
                let _updated = self.user.update_draft(&d.id, edited).is_some();
            }
            self.core.poll_all();
        }
    }

    fn deliver_remote(&self, step: usize) {
        let mut msg = sm_fake_gmail::NewMessage::inbox(
            "Remote <rem@x.test>",
            &format!("Remote msg {step}"),
            "Body from remote.",
        );
        msg.internal_date = Some(u64::try_from(self.core.clock().now().0).unwrap_or(0));
        drop(self.user.add_message(msg));
        self.core.poll_all();
    }

    fn mutate_remote(&mut self, rng: &mut ChaosRng) {
        let remote: Vec<sm_fake_gmail::FakeMessage> = self
            .user
            .messages()
            .into_iter()
            .filter(|m| !m.label_ids.iter().any(|l| l == "DRAFT"))
            .collect();
        if remote.is_empty() {
            return;
        }
        let m = &remote[rng.pick(remote.len())];
        let empty: &[&str] = &[];
        match rng.pick(5) {
            0 => {
                let label = if rng.pick(2) == 0 {
                    "STARRED"
                } else {
                    "UNREAD"
                };
                assert!(self.user.modify_labels(&m.id, &[label], empty));
            }
            1 => {
                let label = if rng.pick(2) == 0 { "STARRED" } else { "INBOX" };
                assert!(self.user.modify_labels(&m.id, empty, &[label]));
            }
            2 => {
                assert!(self.user.modify_labels(&m.id, &["TRASH"], &["INBOX"]));
            }
            3 => {
                assert!(self.user.modify_labels(&m.id, &["SPAM"], &["INBOX"]));
            }
            _ => {
                if m.id != self.protected_msg_id {
                    assert!(self.user.delete_message(&m.id));
                    self.stats.remote_deletes += 1;
                }
            }
        }
        if rng.pick(3) == 0 {
            self.user.expire_history();
        }
        self.core.poll_all();
    }

    fn inject_fault(&mut self, rng: &mut ChaosRng) {
        let apis = [
            "threads.get",
            "history.list",
            "messages.batchModify",
            "drafts.list",
            "drafts.create",
            "drafts.update",
            "drafts.delete",
            "drafts.send",
        ];
        let api = apis[rng.pick(apis.len())];
        let fault = match rng.pick(3) {
            0 => sm_fake_gmail::Fault::Status {
                status: 503,
                reason: "backendError".to_owned(),
                retry_after_secs: None,
            },
            1 => sm_fake_gmail::Fault::Status {
                status: 429,
                reason: "rateLimitExceeded".to_owned(),
                retry_after_secs: Some(1),
            },
            _ => sm_fake_gmail::Fault::NoResponse,
        };
        let fault_id = self
            .fake
            .inject(sm_fake_gmail::Matcher::api(api).once(), fault);
        assert!(fault_id > 0, "injected fault gets a positive id");
        self.stats.faults_injected += 1;
        self.core.poll_all();
    }

    async fn perturb_network_or_restart(
        &mut self,
        rng: &mut ChaosRng,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let now = self.core.clock().advance(60_000);
        assert!(now.0 > 0);
        if rng.pick(2) == 0 {
            self.offline = !self.offline;
            self.fake.set_offline(self.offline).await;
            self.core.probe_network().await;
        } else {
            let clock = self.core.clock().clone();
            let stopped = tokio::time::timeout(Duration::from_secs(5), self.core.stop()).await;
            assert!(
                stopped.is_ok(),
                "mid-run Core::stop finishes within deadline"
            );
            self.core = Self::open_core_with_clock(self.dir.path(), &self.fake, clock).await?;
            let _info = self.core.connect().await?;
            self.stats.restarts += 1;
        }
        Ok(())
    }

    fn assert_queues_and_outbox_converged(&self) -> Result<(), StoreError> {
        use supermonkey_lib::model::OpQueue;

        let (mail_op, draft_op, unsent_outbox, all_outbox) = self.core.read_pool().with(|db| {
            Ok::<_, StoreError>((
                db.next_op(self.account, OpQueue::Mail)?,
                db.next_op(self.account, OpQueue::Drafts)?,
                db.outbox_unsent(self.account)?,
                db.outbox_for_account(self.account)?,
            ))
        })?;
        assert!(mail_op.is_none(), "no stuck mail ops after settle");
        assert!(draft_op.is_none(), "no stuck draft ops after settle");
        assert!(
            unsent_outbox.is_empty(),
            "no stuck unsent outbox rows after settle: {unsent_outbox:?}"
        );
        let remote_msg_ids: std::collections::HashSet<String> =
            self.user.messages().into_iter().map(|m| m.id).collect();
        for row in &all_outbox {
            assert_eq!(
                row.item.state,
                supermonkey_lib::model::OutboxState::Sent,
                "remaining outbox row must be Sent"
            );
            assert!(
                row.item
                    .sent_message_id
                    .as_ref()
                    .is_some_and(|id| remote_msg_ids.contains(id.as_str())),
                "Sent outbox row {:?} must correspond to a message in Gmail",
                row.item
            );
        }
        Ok(())
    }

    fn assert_converged(&self) -> Result<(), StoreError> {
        self.assert_queues_and_outbox_converged()?;

        let mut by_thread: std::collections::HashMap<String, Vec<sm_fake_gmail::FakeMessage>> =
            std::collections::HashMap::new();
        let mut all_remote_threads = std::collections::HashSet::new();
        for msg in self.user.messages() {
            all_remote_threads.insert(msg.thread_id.clone());
            if !msg.label_ids.iter().any(|l| l == "DRAFT") {
                by_thread
                    .entry(msg.thread_id.clone())
                    .or_default()
                    .push(msg);
            }
        }
        for (gtid, msgs) in &by_thread {
            self.assert_thread_converged(gtid, msgs)?;
        }

        // Reverse check: no ghost local threads deleted from Gmail and no expired snoozes.
        let local_threads = self
            .core
            .read_pool()
            .with(|db| db.thread_sync_states(self.account))?;
        for local in local_threads {
            assert!(
                all_remote_threads.contains(local.gmail_id.as_str()),
                "ghost local thread {} remains after remote deletion",
                local.gmail_id.as_str()
            );
            let row = self.core.read_pool().with(|db| db.thread_row(local.id))?;
            if let Some(row) = row {
                assert!(
                    row.snooze_until.is_none(),
                    "expired snooze remained on thread {} after settle",
                    local.gmail_id.as_str()
                );
            }
        }
        self.assert_drafts_converged()?;
        Ok(())
    }

    fn assert_drafts_converged(&self) -> Result<(), StoreError> {
        let (local_drafts, outbox_rows) = self.core.read_pool().with(|db| {
            Ok::<_, StoreError>((
                db.drafts_for_account(self.account)?,
                db.outbox_for_account(self.account)?,
            ))
        })?;
        let sent_draft_ids: std::collections::HashSet<&str> = outbox_rows
            .iter()
            .filter(|o| o.item.state == supermonkey_lib::model::OutboxState::Sent)
            .map(|o| o.item.draft.as_str())
            .collect();
        let remote_draft_ids: std::collections::HashSet<String> =
            self.user.drafts().into_iter().map(|d| d.id).collect();
        let mut local_remote_ids = std::collections::HashSet::new();
        for rec in &local_drafts {
            if rec.in_outbox {
                assert!(
                    sent_draft_ids.contains(rec.id.as_str()),
                    "in_outbox draft {} has no Sent outbox row after settle",
                    rec.id.as_str()
                );
                continue;
            }
            if let Some(gid) = &rec.lifecycle.gmail_draft_id {
                assert!(
                    remote_draft_ids.contains(gid.as_str()),
                    "local draft {} points to missing Gmail draft {}",
                    rec.id.as_str(),
                    gid.as_str()
                );
                local_remote_ids.insert(gid.as_str().to_owned());
            }
        }
        for remote_id in &remote_draft_ids {
            assert!(
                local_remote_ids.contains(remote_id),
                "Gmail draft {remote_id} missing from local drafts after convergence"
            );
        }
        Ok(())
    }

    fn assert_thread_converged(
        &self,
        gtid: &str,
        msgs: &[sm_fake_gmail::FakeMessage],
    ) -> Result<(), StoreError> {
        use supermonkey_lib::model::GmailThreadId;

        let row = self.core.read_pool().with(|db| {
            let tid = db.thread_by_gmail(self.account, &GmailThreadId(gtid.to_owned()))?;
            tid.map(|id| db.thread_row(id))
                .transpose()
                .map(Option::flatten)
        })?;
        let acct_row = self.core.read_pool().with(|db| db.account(self.account))?;
        let labels_summary: Vec<(&str, &[String])> = msgs
            .iter()
            .map(|m| (m.id.as_str(), m.label_ids.as_slice()))
            .collect();
        if thread_in_sync_scope(msgs) {
            assert!(
                row.is_some(),
                "in-scope thread {gtid} missing locally after convergence (msgs={labels_summary:?}, acct_history={:?}, acct_connected={:?})",
                acct_row.as_ref().and_then(|a| a.history_id),
                acct_row.as_ref().map(|a| a.connected),
            );
        }
        if let Some(row) = row {
            assert_thread_flags_match(gtid, msgs, &row);
        }
        Ok(())
    }

    async fn exercise_draft_and_metadata(
        &mut self,
        seed: u64,
        att_added: &sm_fake_gmail::AddedMessage,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use supermonkey_lib::model::ipc::DraftSave;
        use supermonkey_lib::model::{DraftId, DraftKind, GmailThreadId};

        let draft_id = DraftId(format!("chaos-draft-{seed}"));
        self.core
            .save_draft(
                draft_id.clone(),
                DraftSave::Create {
                    account: self.account,
                    kind: DraftKind::New,
                    reply_all: false,
                    thread: None,
                    target: None,
                    started_on_latest: false,
                },
            )
            .await?;
        self.core.discard_draft(draft_id).await?;

        self.settle().await;
        self.assert_converged()?;

        let empty: &[&str] = &[];
        assert!(
            self.user.modify_labels(&att_added.id, &["STARRED"], empty),
            "remote star modification applies to attachment fixture message"
        );
        self.settle().await;
        let att_row = self.core.read_pool().with(|db| {
            let tid =
                db.thread_by_gmail(self.account, &GmailThreadId(att_added.thread_id.clone()))?;
            tid.map(|id| db.thread_row(id))
                .transpose()
                .map(Option::flatten)
        })?;
        assert!(
            att_row.is_some_and(|r| r.has_attachments),
            "metadata refetch preserves has_attachments from prior full fetch"
        );
        Ok(())
    }

    async fn remove_account_and_verify_clean(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.core.remove_account(self.account).await?;
        assert!(
            self.core.wait_idle(Duration::from_secs(5)).await,
            "account removal settles"
        );
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "ReadPool::with requires a higher-ranked closure over Db<'_>"
        )]
        let remaining = self.core.read_pool().with(|db| db.accounts())?;
        assert!(remaining.is_empty(), "removed account deleted from SQLite");
        assert!(
            !dir_has_files(&self.dir.path().join("attachments")),
            "no orphan attachment files after account removal"
        );
        assert!(
            !dir_has_files(&self.dir.path().join("drafts")),
            "no orphan draft files after account removal"
        );
        let stopped = tokio::time::timeout(Duration::from_secs(5), self.core.stop()).await;
        assert!(stopped.is_ok(), "final Core::stop finishes within deadline");
        Ok(())
    }
}

fn thread_in_sync_scope(msgs: &[sm_fake_gmail::FakeMessage]) -> bool {
    msgs.iter().any(|m| {
        let is_live = !m.label_ids.iter().any(|l| l == "TRASH" || l == "SPAM");
        is_live
            && m.label_ids
                .iter()
                .any(|l| matches!(l.as_str(), "INBOX" | "STARRED" | "SENT"))
    })
}

fn assert_thread_flags_match(
    gtid: &str,
    msgs: &[sm_fake_gmail::FakeMessage],
    row: &supermonkey_lib::db::ThreadRow,
) {
    let live: Vec<&sm_fake_gmail::FakeMessage> = msgs
        .iter()
        .filter(|m| !m.label_ids.iter().any(|l| l == "TRASH" || l == "SPAM"))
        .collect();
    let has_live = !live.is_empty();
    let expected_inbox = has_live
        && live
            .iter()
            .any(|m| m.label_ids.iter().any(|l| l == "INBOX"));
    let expected_trash = msgs
        .iter()
        .any(|m| m.label_ids.iter().any(|l| l == "TRASH"));
    let expected_spam = msgs.iter().any(|m| m.label_ids.iter().any(|l| l == "SPAM"));
    let counted: Vec<&sm_fake_gmail::FakeMessage> = if has_live {
        live
    } else {
        msgs.iter().collect()
    };
    let expected_unread = counted
        .iter()
        .any(|m| m.label_ids.iter().any(|l| l == "UNREAD"));
    let expected_starred = has_live
        && counted
            .iter()
            .any(|m| m.label_ids.iter().any(|l| l == "STARRED"));
    assert_eq!(row.has_live, has_live, "has_live converged for {gtid}");
    assert_eq!(row.in_inbox, expected_inbox, "inbox converged for {gtid}");
    assert_eq!(
        row.labels.contains(&SystemLabel::Trash.label_id()),
        expected_trash,
        "trash converged for {gtid}"
    );
    assert_eq!(
        row.labels.contains(&SystemLabel::Spam.label_id()),
        expected_spam,
        "spam converged for {gtid}"
    );
    assert_eq!(row.unread, expected_unread, "unread converged for {gtid}");
    assert_eq!(
        row.labels.contains(&SystemLabel::Starred.label_id()),
        expected_starred,
        "starred converged for {gtid}"
    );
}

fn random_thread_action(rng: &mut ChaosRng, now: Millis) -> ThreadAction {
    match rng.pick(9) {
        0 => ThreadAction::MarkDone,
        1 => ThreadAction::ReturnToInbox,
        2 => ThreadAction::Star,
        3 => ThreadAction::Unstar,
        4 => ThreadAction::MarkRead,
        5 => ThreadAction::MarkUnread,
        6 => ThreadAction::Trash,
        7 => ThreadAction::Spam,
        _ => ThreadAction::Snooze(Millis(now.0 + 3_600_000)),
    }
}

fn dir_has_files(path: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() || (p.is_dir() && dir_has_files(&p)) {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn stateful_chaos_converges_local_state_to_gmail_and_cleans_up() {
    let mut totals = ChaosStats::default();
    for seed in [0xA11C_E001_u64, 0xB0B0_0002, 0xCA05_0003] {
        let mut rng = ChaosRng(seed);
        let (mut env, att_added) = ChaosEnv::seed().await.unwrap();
        for step in 0..48 {
            env.run_step(&mut rng, step).await.unwrap();
        }
        env.exercise_draft_and_metadata(seed, &att_added)
            .await
            .unwrap();
        totals.merge(&env.stats);
        env.remove_account_and_verify_clean().await.unwrap();
    }
    assert!(
        totals.offline_actions > 0,
        "chaos must execute actions offline"
    );
    assert!(totals.drafts_created > 0, "chaos must create drafts");
    assert!(totals.drafts_sent > 0, "chaos must send drafts");
    assert!(totals.drafts_discarded > 0, "chaos must discard drafts");
    assert!(
        totals.attachments_added > 0,
        "chaos must attach draft files"
    );
    assert!(
        totals.remote_deletes > 0,
        "chaos must delete remote messages"
    );
    assert!(totals.faults_injected > 0, "chaos must inject faults");
    assert!(totals.restarts > 0, "chaos must restart core mid-run");
    assert!(
        totals.held_races > 0,
        "chaos must force mid-flight held races"
    );
}

fn missing_body_threads(
    core: &Core,
    account: AccountId,
) -> Result<Vec<supermonkey_lib::model::GmailThreadId>, StoreError> {
    core.read_pool().with(|db| {
        let states = db.thread_sync_states(account)?;
        let tids: Vec<supermonkey_lib::model::ThreadId> = states.iter().map(|s| s.id).collect();
        let needing = db.threads_needing_bodies(&tids)?;
        Ok(states
            .into_iter()
            .filter_map(|s| needing.contains(&s.id).then_some(s.gmail_id))
            .collect())
    })
}

async fn settle_with_retries(core: &Core) {
    for _ in 0..4 {
        assert!(
            core.clock().advance(120_000).0 > 0,
            "manual clock advances during retry settle"
        );
        core.wake_retrying();
        core.poll_all();
        assert!(
            core.wait_idle(Duration::from_secs(10)).await,
            "core settles after retry"
        );
    }
}

fn seed_body_recovery_fixture(
    dir: &Path,
    fake: &sm_fake_gmail::FakeGmail,
    base_ms: i64,
) -> Result<(sm_fake_gmail::FakeUser, AccountId), Box<dyn std::error::Error>> {
    use supermonkey_lib::db::with_write_tx;
    use supermonkey_lib::gmail::{RefreshToken, TokenFile};

    let user = fake.add_user("ana@acme.test");
    user.set_display_name("Ana");
    for i in 0..8_i64 {
        let mut m = sm_fake_gmail::NewMessage::inbox(
            "Bob <bob@x.test>",
            &format!("Inbox {i}"),
            &format!("Inbox body {i}"),
        );
        m.internal_date = Some(u64::try_from(base_ms - i * 1_000).unwrap_or(0));
        drop(user.add_message(m));
    }
    for i in 0..2_i64 {
        let mut m = sm_fake_gmail::NewMessage::inbox(
            "Star <star@x.test>",
            &format!("Starred {i}"),
            &format!("Starred body {i}"),
        );
        m.labels = vec!["STARRED".to_owned()];
        m.internal_date = Some(u64::try_from(base_ms - 50_000 - i * 1_000).unwrap_or(0));
        drop(user.add_message(m));
    }
    TokenFile::new(dir.join("tokens.json"))
        .store(user.email(), RefreshToken::new(user.refresh_token()))?;
    let account = with_write_tx(&dir.join("mail.db"), |tx| {
        Ok::<_, StoreError>(tx.create_account("ana@acme.test", "Ana")?.id)
    })?;
    Ok((user, account))
}

fn inject_once_503(fake: &sm_fake_gmail::FakeGmail, api: &str) {
    let fault_id = fake.inject(
        sm_fake_gmail::Matcher::api(api).once(),
        sm_fake_gmail::Fault::Status {
            status: 503,
            reason: "backendError".to_owned(),
            retry_after_secs: None,
        },
    );
    assert!(fault_id > 0, "injected transient 503 for {api}");
}

#[tokio::test]
async fn sync_fetches_missing_bodies_after_transient_thread_failure_resync_and_restart() {
    let base_ms = 1_762_000_000_000_i64;
    let dir = tempfile::tempdir().unwrap();
    let fake = sm_fake_gmail::FakeGmail::start();
    let (user, account) = seed_body_recovery_fixture(dir.path(), &fake, base_ms).unwrap();

    inject_once_503(&fake, "threads.get");
    let core = ChaosEnv::open_core(dir.path(), &fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "initial failed attempt settles"
    );
    settle_with_retries(&core).await;
    assert_eq!(
        missing_body_threads(&core, account).unwrap(),
        Vec::<supermonkey_lib::model::GmailThreadId>::new(),
        "every inbox and starred thread gets a body after a transient first-sync failure"
    );

    user.expire_history();
    for i in 0..4_i64 {
        let mut m = sm_fake_gmail::NewMessage::inbox(
            "Resync <resync@x.test>",
            &format!("Resync {i}"),
            &format!("Resync body {i}"),
        );
        m.internal_date = Some(u64::try_from(base_ms + (i + 1) * 1_000).unwrap_or(0));
        drop(user.add_message(m));
    }
    inject_once_503(&fake, "threads.get");
    core.poll_all();
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "initial failed resync settles"
    );
    settle_with_retries(&core).await;
    assert_eq!(
        missing_body_threads(&core, account).unwrap(),
        Vec::<supermonkey_lib::model::GmailThreadId>::new(),
        "every new thread gets a body after a transient full-resync failure"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), core.stop())
            .await
            .is_ok(),
        "first core stops cleanly"
    );
}

#[tokio::test]
async fn reopening_mid_first_sync_downloads_remaining_bodies() {
    let base_ms = 1_762_000_000_000_i64;
    let restart_dir = tempfile::tempdir().unwrap();
    let restart_fake = sm_fake_gmail::FakeGmail::start();
    let (_user2, account2) =
        seed_body_recovery_fixture(restart_dir.path(), &restart_fake, base_ms).unwrap();
    inject_once_503(&restart_fake, "drafts.list");
    let core2 = ChaosEnv::open_core(restart_dir.path(), &restart_fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(
        core2.wait_idle(Duration::from_secs(10)).await,
        "mid-first-sync failure settles before restart"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), core2.stop())
            .await
            .is_ok(),
        "mid-first-sync core stops cleanly"
    );
    let reopened = ChaosEnv::open_core(restart_dir.path(), &restart_fake, Millis(base_ms + 60_000))
        .await
        .unwrap();
    assert!(
        reopened.wait_idle(Duration::from_secs(10)).await,
        "reopened core finishes first sync"
    );
    assert_eq!(
        missing_body_threads(&reopened, account2).unwrap(),
        Vec::<supermonkey_lib::model::GmailThreadId>::new(),
        "reopening after mid-first-sync quit still downloads bodies for all inbox and starred threads"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), reopened.stop())
            .await
            .is_ok(),
        "reopened core stops cleanly"
    );
}

#[tokio::test]
async fn listing_search_debounce_and_retrying_timer_arm_synchronously() {
    use supermonkey_lib::model::SyncStatus;
    use supermonkey_lib::model::ipc::ListQuery;

    let base_ms = 1_762_000_000_000_i64;
    let dir = tempfile::tempdir().unwrap();
    let fake = sm_fake_gmail::FakeGmail::start();
    let (user, account) = seed_body_recovery_fixture(dir.path(), &fake, base_ms).unwrap();
    let mut archived = sm_fake_gmail::NewMessage::inbox(
        "Arch <arch@x.test>",
        "Needle 42",
        "Only searchable on Gmail",
    );
    archived.labels.clear();
    archived.internal_date = Some(u64::try_from(base_ms - 5_000).unwrap_or(0));
    drop(user.add_message(archived));

    let core = ChaosEnv::open_core(dir.path(), &fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(core.wait_idle(Duration::from_secs(10)).await);

    let search = ListQuery::Search {
        account,
        query: "Needle 42".to_owned(),
    };
    core.watch_listing(search.clone());
    // Advance without yielding on current_thread to force the pre-poll spawn race.
    assert_eq!(core.clock().advance(300), Millis(base_ms + 300));
    assert!(
        core.activity().busy_count() >= 1,
        "waking search debounce must hold activity busy until listing starts"
    );
    assert!(core.wait_idle(Duration::from_secs(10)).await);
    let snap = core.get_list(search.clone()).await.unwrap();
    assert_eq!(snap.ids.len(), 1, "remote search hit must be fetched");
    core.unwatch_listing(&search);

    let fault_id = fake.inject(
        sm_fake_gmail::Matcher::api("history.list"),
        sm_fake_gmail::Fault::Status {
            status: 503,
            reason: "backendError".to_owned(),
            retry_after_secs: None,
        },
    );
    assert!(fault_id > 0);
    core.poll_all();
    assert!(core.wait_idle(Duration::from_secs(10)).await);
    assert_eq!(core.clock().advance(30_000), Millis(base_ms + 30_300));
    assert!(
        core.activity().busy_count() >= 1,
        "waking retrying timer must hold activity busy until status persists"
    );
    assert!(core.wait_idle(Duration::from_secs(10)).await);
    let summary = core.get_account_summary(account).await.unwrap().unwrap();
    assert_eq!(summary.account.sync_status, SyncStatus::Retrying);

    core.stop().await;
}

fn invoke_mock(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> Result<tauri::ipc::InvokeResponseBody, serde_json::Value> {
    let url = "tauri://localhost"
        .parse()
        .map_err(|err| serde_json::json!(format!("{err}")))?;
    tauri::test::get_ipc_response(
        webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.to_owned(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url,
            body: tauri::ipc::InvokeBody::Json(body),
            headers: tauri::http::HeaderMap::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_owned(),
        },
    )
}

fn invoke_ok<T: serde::de::DeserializeOwned>(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> Result<T, String> {
    let reply = invoke_mock(webview, cmd, body).map_err(|e| e.to_string())?;
    reply.deserialize().map_err(|e| e.to_string())
}

#[test]
fn tauri_command_handler_dispatches_ipc_and_serializes_command_errors() {
    use supermonkey_lib::model::ipc::{
        AppState, CommandError, ConversationData, LaunchInfo, SnoozeChoice,
    };
    use tauri::test::{mock_builder, mock_context, noop_assets};

    let dir = tempfile::tempdir().unwrap();
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_fake, session) = tauri::async_runtime::block_on(async {
        let fake = sm_fake_gmail::FakeGmail::start();
        let core = ChaosEnv::open_core(dir.path(), &fake, Millis(1_762_000_000_000))
            .await
            .unwrap();
        let host = Box::new(TestHost {
            exited: Arc::clone(&exited),
        });
        (fake, Session::new(core, host))
    });

    let app = mock_builder()
        .manage(session.clone())
        .invoke_handler(supermonkey_lib::host::commands::handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .unwrap();

    let launch: LaunchInfo = invoke_ok(&webview, "connect", serde_json::json!({})).unwrap();
    assert!(
        launch.max_attachment_bytes > 0,
        "connect returns launch info"
    );

    let state: AppState = invoke_ok(&webview, "get_app_state", serde_json::json!({})).unwrap();
    assert!(state.accounts.is_empty(), "fresh app has no accounts");

    let conv: ConversationData = invoke_ok(
        &webview,
        "get_conversation",
        serde_json::json!({ "thread": 999, "trashMode": false, "open": false }),
    )
    .unwrap();
    assert!(conv.gone, "camelCase trashMode reaches get_conversation");

    let choices: Vec<SnoozeChoice> = invoke_ok(
        &webview,
        "snooze_options",
        serde_json::json!({ "text": "" }),
    )
    .unwrap();
    assert!(!choices.is_empty(), "snooze_options returns picker choices");

    let err_val = invoke_mock(
        &webview,
        "open_url",
        serde_json::json!({ "url": "javascript:alert(1)" }),
    )
    .expect_err("disallowed scheme must return CommandError");
    let err: CommandError = serde_json::from_value(err_val).unwrap();
    assert_eq!(err.kind, ErrorKind::Other, "error kind serializes cleanly");
    assert_eq!(
        err.message, "Unsupported link scheme",
        "error message matches"
    );

    tauri::async_runtime::block_on(session.terminate());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "seeds uncached Done threads, holds all 4 threads.get concurrently, releases in reverse order, and checks exact page order"
)]
async fn listing_page_fetches_uncached_threads_concurrently_in_page_order() {
    use supermonkey_lib::db::with_write_tx;
    use supermonkey_lib::gmail::{RefreshToken, TokenFile};
    use supermonkey_lib::model::View;
    use supermonkey_lib::model::ipc::ListQuery;

    let base_ms = 1_762_000_000_000_i64;
    let dir = tempfile::tempdir().unwrap();
    let fake = sm_fake_gmail::FakeGmail::start();
    let user = fake.add_user("ana@acme.test");
    user.set_display_name("Ana");

    let mut archived = Vec::new();
    for i in 0..4_i64 {
        let mut msg = sm_fake_gmail::NewMessage::inbox(
            "Bob <bob@x.test>",
            &format!("Done {i}"),
            &format!("Done body {i}"),
        );
        msg.labels = Vec::new();
        msg.internal_date = Some(u64::try_from(base_ms - i * 1_000).unwrap_or(0));
        archived.push(user.add_message(msg).thread_id);
    }

    TokenFile::new(dir.path().join("tokens.json"))
        .store(user.email(), RefreshToken::new(user.refresh_token()))
        .unwrap();
    let account = with_write_tx(&dir.path().join("mail.db"), |tx| {
        Ok::<_, StoreError>(tx.create_account("ana@acme.test", "Ana")?.id)
    })
    .unwrap();

    let core = ChaosEnv::open_core(dir.path(), &fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "initial sync settles"
    );

    let holds: Vec<u64> = archived
        .iter()
        .map(|gtid| {
            fake.inject(
                sm_fake_gmail::Matcher::new("GET", &format!("*/threads/{gtid}"))
                    .for_api("threads.get"),
                sm_fake_gmail::Fault::Hold,
            )
        })
        .collect();

    let query = ListQuery::View {
        account,
        view: View::Done,
    };
    core.watch_listing(query.clone());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while fake.held() < 4 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        fake.held(),
        4,
        "all 4 uncached listing hits should fetch concurrently"
    );

    for &hold in holds.iter().rev() {
        assert_eq!(fake.release(hold, None), 1, "release held thread fetch");
    }
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "listing finishes after releasing holds"
    );

    let snap = core.get_list(query).await.unwrap();
    let by_key: std::collections::HashMap<&str, &str> = snap
        .rows
        .iter()
        .map(|r| (r.key.as_str(), r.subject.as_str()))
        .collect();
    let subjects: Vec<&str> = snap
        .ids
        .iter()
        .filter_map(|e| by_key.get(e.key.as_str()).copied())
        .collect();
    assert_eq!(
        subjects,
        vec!["Done 0", "Done 1", "Done 2", "Done 3"],
        "listing preserves exact display order despite reverse fetch completion"
    );

    core.stop().await;
}

#[tokio::test]
async fn event_seq_and_db_rev_stay_separate_for_missing_draft_reads() {
    use supermonkey_lib::model::{DraftId, EventSeq};

    let (_dir, core, _changes) = open_test_core(Millis(1_000_000)).await;
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "Db carries a lifetime so a closure is needed for ReadPool::with HRTB"
    )]
    let read_rev = || core.read_pool().with(|db| db.rev()).unwrap();

    let initial_db_rev = read_rev();
    let initial_seq = core.latest_event_seq();
    assert_eq!(initial_seq, EventSeq(0), "event seq starts at 0");

    core.probe_network().await;
    let after_seq = core.latest_event_seq();
    assert!(
        after_seq > initial_seq,
        "non-DB network transition advances EventSeq"
    );
    let after_db_rev = read_rev();
    assert_eq!(
        after_db_rev, initial_db_rev,
        "non-DB network transition leaves SQLite meta.rev unchanged"
    );

    let missing = core
        .get_draft(DraftId("missing-draft".to_owned()))
        .await
        .unwrap();
    assert!(missing.gone);
    assert_eq!(
        missing.rev, initial_db_rev,
        "missing draft reports SQLite meta.rev, not EventSeq"
    );

    let opened = core
        .open_draft(DraftId("missing-draft".to_owned()))
        .await
        .unwrap();
    assert!(opened.gone);
    assert_eq!(
        opened.rev, initial_db_rev,
        "open_draft for missing draft reports SQLite meta.rev, not EventSeq"
    );

    core.stop().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies modify coalescing, FIFO barrier on non-matching ops, and 1,000-ID batch cap"
)]
async fn modify_ops_coalesce_matching_runs_and_respect_barriers_and_limit() {
    use supermonkey_lib::db::with_write_tx;
    use supermonkey_lib::gmail::{RefreshToken, TokenFile};
    use supermonkey_lib::model::ipc::ListQuery;
    use supermonkey_lib::model::{ThreadId, View};

    let base_ms = 1_762_000_000_000_i64;
    let dir = tempfile::tempdir().unwrap();
    let fake = sm_fake_gmail::FakeGmail::start();
    let user = fake.add_user("ana@acme.test");
    user.set_display_name("Ana");

    // 22 threads x 50 messages = 1,100 messages (> 1,000 batchModify cap), plus 1 barrier thread
    // and 3 trailing threads to test FIFO ordering across a non-matching action.
    for t in 0..26_i64 {
        let count = if t < 22 { 50_i64 } else { 1_i64 };
        let mut first = sm_fake_gmail::NewMessage::inbox(
            "Bob <bob@x.test>",
            &format!("Batch thread {t:02}"),
            "First message",
        );
        first.internal_date = Some(u64::try_from(base_ms - t * 60_000).unwrap_or(0));
        let added = user.add_message(first);
        for m in 1..count {
            let mut reply = sm_fake_gmail::NewMessage::inbox(
                "Bob <bob@x.test>",
                &format!("Re: Batch thread {t:02}"),
                &format!("Reply {m}"),
            );
            reply.thread_id = Some(added.thread_id.clone());
            reply.internal_date = Some(u64::try_from(base_ms - t * 60_000 + m * 10).unwrap_or(0));
            drop(user.add_message(reply));
        }
    }

    TokenFile::new(dir.path().join("tokens.json"))
        .store(user.email(), RefreshToken::new(user.refresh_token()))
        .unwrap();
    let account = with_write_tx(&dir.path().join("mail.db"), |tx| {
        Ok::<_, StoreError>(tx.create_account("ana@acme.test", "Ana")?.id)
    })
    .unwrap();

    let core = ChaosEnv::open_core(dir.path(), &fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(
        core.wait_idle(Duration::from_secs(15)).await,
        "initial sync settles"
    );

    let list = core
        .get_list(ListQuery::View {
            account,
            view: View::Inbox,
        })
        .await
        .unwrap();
    let tids: Vec<ThreadId> = list
        .ids
        .iter()
        .map(|e| ThreadId(e.key.parse().unwrap()))
        .collect();
    assert_eq!(tids.len(), 26, "all 26 inbox threads synced");

    fake.set_offline(true).await;
    core.probe_network().await;

    // Queue: 22 MarkDone (1,100 msgs), 1 Trash barrier (1 msg), 3 MarkDone (3 msgs).
    core.apply_thread_action(account, tids[0..22].to_vec(), ThreadAction::MarkDone)
        .await
        .unwrap();
    core.apply_thread_action(account, vec![tids[22]], ThreadAction::Trash)
        .await
        .unwrap();
    core.apply_thread_action(account, tids[23..26].to_vec(), ThreadAction::MarkDone)
        .await
        .unwrap();

    let since = fake.requests().last().map_or(0, |r| r.seq + 1);
    fake.set_offline(false).await;
    core.probe_network().await;
    assert!(
        core.wait_idle(Duration::from_secs(15)).await,
        "batched ops drain cleanly"
    );

    let reqs: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|r| r.seq >= since && r.info.api == "messages.batchModify")
        .collect();
    let counts: Vec<usize> = reqs
        .iter()
        .map(|r| {
            r.body
                .as_ref()
                .and_then(|b| b.get("ids"))
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len)
        })
        .collect();
    assert_eq!(
        counts,
        vec![1000, 100, 1, 3],
        "22 identical MarkDone ops split at 1,000 IDs, Trash acts as a FIFO barrier, and trailing 3 coalesce"
    );
    assert!(
        reqs.iter()
            .all(|r| r.answer == Some(sm_fake_gmail::Answer::Status(204))),
        "every batchModify call succeeds"
    );

    let inbox_left: usize = user
        .messages()
        .into_iter()
        .filter(|m| m.label_ids.iter().any(|l| l == "INBOX"))
        .count();
    assert_eq!(inbox_left, 0, "every message left Inbox on Gmail");
    core.stop().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies binary-split isolation when one thread inside a coalesced batch was deleted on Gmail"
)]
async fn modify_batch_isolates_deleted_thread_without_reversing_valid_ops() {
    use supermonkey_lib::db::with_write_tx;
    use supermonkey_lib::gmail::{RefreshToken, TokenFile};
    use supermonkey_lib::model::ipc::ListQuery;
    use supermonkey_lib::model::{ThreadId, View};

    let base_ms = 1_762_000_000_000_i64;
    let dir = tempfile::tempdir().unwrap();
    let fake = sm_fake_gmail::FakeGmail::start();
    let user = fake.add_user("ana@acme.test");
    user.set_display_name("Ana");

    let mut gmail_threads = Vec::new();
    for i in 0..5_i64 {
        let mut msg =
            sm_fake_gmail::NewMessage::inbox("Bob <bob@x.test>", &format!("Thread {i}"), "Body");
        msg.internal_date = Some(u64::try_from(base_ms - i * 1_000).unwrap_or(0));
        gmail_threads.push(user.add_message(msg).thread_id);
    }

    TokenFile::new(dir.path().join("tokens.json"))
        .store(user.email(), RefreshToken::new(user.refresh_token()))
        .unwrap();
    let account = with_write_tx(&dir.path().join("mail.db"), |tx| {
        Ok::<_, StoreError>(tx.create_account("ana@acme.test", "Ana")?.id)
    })
    .unwrap();

    let core = ChaosEnv::open_core(dir.path(), &fake, Millis(base_ms))
        .await
        .unwrap();
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "initial sync settles"
    );

    let list = core
        .get_list(ListQuery::View {
            account,
            view: View::Inbox,
        })
        .await
        .unwrap();
    let tids: Vec<ThreadId> = list
        .ids
        .iter()
        .map(|e| ThreadId(e.key.parse().unwrap()))
        .collect();
    assert_eq!(tids.len(), 5, "all 5 threads synced");

    fake.set_offline(true).await;
    core.probe_network().await;
    core.apply_thread_action(account, tids, ThreadAction::MarkDone)
        .await
        .unwrap();

    // Delete thread #2 remotely while the batch is queued offline.
    user.delete_thread(&gmail_threads[2]);

    fake.set_offline(false).await;
    core.probe_network().await;
    assert!(
        core.wait_idle(Duration::from_secs(10)).await,
        "batch isolates missing thread and finishes"
    );

    let summary = core
        .get_account_summary(account)
        .await
        .unwrap()
        .expect("account exists");
    assert_eq!(summary.queued_ops, 0, "all ops drained");
    assert!(
        summary.notices.is_empty(),
        "404 prune produces no error notice"
    );

    let inbox_left: usize = user
        .messages()
        .into_iter()
        .filter(|m| m.label_ids.iter().any(|l| l == "INBOX"))
        .count();
    assert_eq!(inbox_left, 0, "all 4 surviving threads archived on Gmail");
    core.stop().await;
}
