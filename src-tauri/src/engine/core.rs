use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(any(test, feature = "fake"))]
use std::time::Duration;

use parking_lot::Mutex;
use thiserror::Error;
use tokio::sync::mpsc;

use crate::db::{OpenedWriter, Priority as StorePriority, ReadPool, StoreError, Writer};
use crate::gmail::{
    HttpClient, OAuthConfig, Priority as GmailPriority, QuotaConfig, Scheduler, TokenFile,
};
use crate::model::ipc::{CommandError, ErrorKind};
use crate::model::{AccountId, EventSeq, SettingKey, SplitId, ThreadId};

use super::actions;
use super::events::{Effect, EffectBus, NewMailAlert};
use super::files::DraftFiles;
use super::listings::ListingManager;
use super::network::Network;
use super::notify::{NotificationTracker, refresh_badge};
use super::runtime::{Activity, Busy, Clock, Kick, Tasks};
use super::snooze::{next_snooze, run_snooze_loop, wake_due_snoozes};
use super::sync::drafts::{download_carried_draft_attachments, reload_single_draft_from_gmail};
use super::sync::{AccountManager, GmailEnv};
use super::writer_state::{ChangeNotifier, ChangeSink, Presence, WriterState};

const READ_POOL_SIZE: usize = 4;

pub(crate) fn log_err<T, E: std::fmt::Display>(what: &'static str, res: Result<T, E>) {
    if let Err(err) = res {
        tracing::warn!(error = %err, "failed to {what}");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub account: String,
    pub thread: Option<ThreadId>,
    pub title: String,
    pub body: String,
}

pub trait Platform: Send + Sync {
    fn open_url(&self, url: &str) -> Result<(), CoreError>;
    fn open_file(&self, path: &Path) -> Result<(), CoreError>;
    fn notify(&self, notification: Notification);
    fn set_badge(&self, count: u32);
}

#[derive(Debug, Error)]
#[error("{message}")]
pub struct CoreError {
    pub kind: ErrorKind,
    pub message: String,
    pub split: Option<SplitId>,
    pub internal: bool,
}

impl From<StoreError> for CoreError {
    fn from(err: StoreError) -> Self {
        Self::internal(err.to_string())
    }
}

impl CoreError {
    #[must_use]
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Other,
            message: message.into(),
            split: None,
            internal: false,
        }
    }

    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Other,
            message: message.into(),
            split: None,
            internal: true,
        }
    }

    #[must_use]
    pub fn sign_in_cancelled() -> Self {
        Self {
            kind: ErrorKind::SignInCancelled,
            message: "Sign-in was cancelled".to_owned(),
            split: None,
            internal: false,
        }
    }

    #[must_use]
    pub fn draft_gone() -> Self {
        Self {
            kind: ErrorKind::DraftGone,
            message: "Draft was sent or deleted elsewhere".to_owned(),
            split: None,
            internal: false,
        }
    }

    #[must_use]
    pub fn split_rule(split: SplitId, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::SplitRule,
            message: message.into(),
            split: Some(split),
            internal: false,
        }
    }

    #[must_use]
    pub fn into_command_error(self) -> CommandError {
        let message = if self.internal {
            tracing::warn!(detail = %self.message, "redacting internal command error");
            "Something went wrong inside Supermonkey".to_owned()
        } else {
            self.message
        };
        CommandError {
            kind: self.kind,
            message,
            split: self.split,
        }
    }
}

impl From<CoreError> for CommandError {
    fn from(err: CoreError) -> Self {
        err.into_command_error()
    }
}

#[derive(Debug, Clone)]
pub struct CoreConfig {
    pub data_dir: PathBuf,
    pub gmail_base_url: String,
    pub oauth: OAuthConfig,
    pub quota: QuotaConfig,
    pub clock: Clock,
}

pub(crate) struct SyncEnv {
    pub(crate) pool: Arc<ReadPool>,
    pub(crate) writer: Writer<WriterState>,
    pub(crate) clock: Clock,
    pub(crate) network: Network,
    pub(crate) activity: Activity,
    pub(crate) files: DraftFiles,
    pub(crate) bus: EffectBus,
    pub(crate) notifier: ChangeNotifier,
}

impl std::fmt::Debug for SyncEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncEnv").finish_non_exhaustive()
    }
}

pub struct Core {
    pub(super) data_dir: PathBuf,
    pub(super) http: HttpClient,
    pub(super) pool: Arc<ReadPool>,
    pub(super) writer: Writer<WriterState>,
    pub(super) clock: Clock,
    activity: Activity,
    tasks: Tasks,
    pub(super) files: DraftFiles,
    pub(super) accounts: AccountManager,
    pub(super) listings: ListingManager,
    pub(super) network: Network,
    notifications: NotificationTracker,
    snooze_kick: Kick,
    badge_kick: Kick,
    pub(super) platform: Box<dyn Platform>,
    pub(super) presence: Arc<Mutex<Presence>>,
    pub(super) notifier: ChangeNotifier,
    pub(super) bus: EffectBus,
    effects_rx: Mutex<Option<mpsc::UnboundedReceiver<(Effect, Busy)>>>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl Core {
    #[expect(
        clippy::too_many_lines,
        reason = "wires store, read pool, scheduler, accounts, listings, and network monitor"
    )]
    pub fn open(config: CoreConfig, platform: Box<dyn Platform>) -> Result<Arc<Self>, CoreError> {
        let http = HttpClient::new().map_err(|e| CoreError::internal(e.to_string()))?;
        let db_path = config.data_dir.join("mail.db");
        let tokens = Arc::new(TokenFile::new(config.data_dir.join("tokens.json")));
        let files = DraftFiles::new(&config.data_dir);
        let activity = Activity::new();
        let (bus, effects_rx) = EffectBus::new(activity.clone());
        let presence = Arc::new(Mutex::new(Presence::default()));

        let opened = OpenedWriter::open(&db_path)?;

        let pool_size = NonZeroUsize::new(READ_POOL_SIZE).unwrap_or(NonZeroUsize::MIN);
        let pool = Arc::new(ReadPool::open(&db_path, pool_size)?);
        let notifier = ChangeNotifier::new();

        let writer_state = WriterState::new(
            config.clock.clone(),
            bus.clone(),
            Arc::clone(&presence),
            notifier.clone(),
        );
        let writer = opened.start(
            &db_path,
            writer_state,
            WriterState::on_commit,
            WriterState::on_rollback,
        )?;

        let tasks = Tasks::new(activity.clone());
        let scheduler = Scheduler::new(config.quota);
        let network = Network::new(
            &config.gmail_base_url,
            http.clone(),
            bus.clone(),
            notifier.clone(),
            config.clock.clone(),
            activity.clone(),
        );

        let env = Arc::new(SyncEnv {
            pool: Arc::clone(&pool),
            writer: writer.clone(),
            clock: config.clock.clone(),
            network: network.clone(),
            activity: activity.clone(),
            files: files.clone(),
            bus: bus.clone(),
            notifier: notifier.clone(),
        });
        let accounts = AccountManager::new(
            GmailEnv {
                http: http.clone(),
                base_url: config.gmail_base_url,
                oauth: config.oauth,
                tokens,
                scheduler,
            },
            Arc::clone(&env),
            tasks.child(),
        );
        let listings = ListingManager::new(accounts.clone(), env, tasks.child());

        Ok(Arc::new(Self {
            data_dir: config.data_dir,
            http,
            pool,
            writer,
            clock: config.clock,
            activity,
            tasks,
            files,
            accounts,
            listings,
            network,
            notifications: NotificationTracker::new(),
            snooze_kick: Kick::new(),
            badge_kick: Kick::new(),
            platform,
            presence,
            notifier,
            bus,
            effects_rx: Mutex::new(Some(effects_rx)),
        }))
    }

    pub fn set_change_sink(&self, sink: Option<ChangeSink>) {
        self.notifier.set_sink(sink);
    }

    #[must_use]
    pub fn latest_event_seq(&self) -> EventSeq {
        self.notifier.latest_seq()
    }

    async fn sweep_crashed_drafts(&self) {
        let now = self.clock.now();
        log_err(
            "sweep untouched local drafts at launch",
            self.writer
                .call(StorePriority::Sync, move |tx, state| {
                    actions::sweep_untouched_drafts(tx, state)?;
                    for mut ob in tx.read().outbox_all()? {
                        if ob.item.state == crate::model::OutboxState::Sent {
                            tx.delete_undo_for_outbox(ob.item.account, ob.item.id)?;
                            tx.delete_outbox(ob.item.id)?;
                            tx.delete_draft(&ob.item.draft)?;
                            state.emit(Effect::RemoveDraftFiles(ob.item.draft));
                        } else if ob.item.state == crate::model::OutboxState::Waiting
                            && ob.item.send_after < now
                            && !ob.item.delayed
                        {
                            ob.item.delayed = true;
                            tx.update_outbox(&ob.item)?;
                        }
                    }
                    Ok::<_, StoreError>(())
                })
                .await,
        );
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), CoreError> {
        self.sweep_crashed_drafts().await;
        log_err(
            "wake due snoozes at launch",
            wake_due_snoozes(&self.writer, &self.clock).await,
        );
        if let Ok((live_drafts, live_atts)) = self
            .pool
            .read(|db| Ok::<_, StoreError>((db.all_draft_ids()?, db.all_live_attachment_paths()?)))
            .await
        {
            let files = self.files.clone();
            log_err(
                "sweep orphan draft and attachment files",
                tokio::task::spawn_blocking(move || {
                    files.sweep_orphans(&live_drafts);
                    files.sweep_orphan_attachments(&live_atts);
                })
                .await,
            );
        }
        refresh_badge(&self.pool, self.platform.as_ref()).await;

        let effects_rx = self.effects_rx.lock().take();
        if let Some(rx) = effects_rx {
            let core = Arc::clone(self);
            let cancel = self.tasks.token();
            self.tasks.spawn(async move {
                run_effect_loop(core, rx, cancel).await;
            });
        }

        let badge_core = Arc::clone(self);
        let badge_cancel = self.tasks.token();
        self.tasks.spawn(async move {
            run_badge_loop(badge_core, badge_cancel).await;
        });

        let initial_snooze = next_snooze(&self.pool).await;
        let snooze_cancel = self.tasks.token();
        self.tasks.spawn(run_snooze_loop(
            Arc::clone(&self.pool),
            self.writer.clone(),
            self.clock.clone(),
            self.snooze_kick.clone(),
            self.activity.clone(),
            snooze_cancel,
            initial_snooze,
        ));

        self.network.spawn_probe(&self.tasks);
        self.accounts.start_existing().await?;
        Ok(())
    }

    pub async fn stop(&self) {
        self.listings.reset();
        self.tasks.stop().await;
        self.pool.close();
        log_err("stop database writer", self.writer.stop().await);
    }

    pub fn on_focus(&self, focused: bool) -> Option<(AccountId, Option<ThreadId>)> {
        let open_target = self.notifications.set_focused(focused, &self.clock);
        if focused {
            self.accounts.on_focus();
        }
        open_target
    }

    #[must_use]
    pub const fn clock(&self) -> &Clock {
        &self.clock
    }

    #[must_use]
    pub fn enter_busy(&self) -> Busy {
        self.activity.enter()
    }

    pub fn poll_all(&self) {
        self.accounts.poll_all();
    }

    #[cfg(any(test, feature = "fake"))]
    pub async fn probe_network(&self) {
        self.network.probe_now().await;
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn wake_retrying(&self) {
        self.accounts.wake_retrying();
    }

    #[cfg(any(test, feature = "fake"))]
    #[must_use]
    pub const fn activity(&self) -> &Activity {
        &self.activity
    }

    #[cfg(any(test, feature = "fake"))]
    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        self.activity.wait_idle(timeout).await
    }

    #[cfg(any(test, feature = "fake"))]
    #[must_use]
    pub fn read_pool(&self) -> &ReadPool {
        &self.pool
    }

    #[cfg(any(test, feature = "fake"))]
    #[must_use]
    pub const fn writer(&self) -> &Writer<WriterState> {
        &self.writer
    }
}

async fn run_badge_loop(core: Arc<Core>, cancel: tokio_util::sync::CancellationToken) {
    loop {
        let Some(guard) = core.badge_kick.wait(&core.activity, &cancel).await else {
            return;
        };
        refresh_badge(&core.pool, core.platform.as_ref()).await;
        drop(guard);
    }
}

async fn run_effect_loop(
    core: Arc<Core>,
    mut rx: mpsc::UnboundedReceiver<(Effect, Busy)>,
    cancel: tokio_util::sync::CancellationToken,
) {
    loop {
        let item = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            next = rx.recv() => match next {
                Some(i) => i,
                None => return,
            }
        };
        let (effect, busy) = item;
        handle_effect(&core, effect, busy);
    }
}

fn spawn_effect<F, Fut>(core: &Arc<Core>, busy: Busy, run: F)
where
    F: FnOnce(Arc<Core>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let fut = run(Arc::clone(core));
    core.tasks.spawn(async move {
        let _busy = busy;
        fut.await;
    });
}

fn spawn_file_cleanup<F>(core: &Arc<Core>, busy: Busy, what: &'static str, job: F)
where
    F: FnOnce(&DraftFiles) + Send + 'static,
{
    spawn_effect(core, busy, move |c| async move {
        let files = c.files.clone();
        log_err(what, tokio::task::spawn_blocking(move || job(&files)).await);
    });
}

fn handle_effect(core: &Arc<Core>, effect: Effect, busy: Busy) {
    match effect {
        Effect::KickOps(account) => core.accounts.kick_ops(account),
        Effect::KickOutbox(account) => core.accounts.kick_outbox(account),
        Effect::KickSnooze => core.snooze_kick.wake(&core.activity),
        Effect::RefreshBadge => core.badge_kick.wake(&core.activity),
        Effect::CancelAccountListings(account) => core.listings.cancel_account(account),
        Effect::NetworkChanged { online: false } => core.accounts.on_offline(),
        Effect::RemoveAccount { account, email } => core.accounts.remove_account(account, email),
        Effect::EnsureDraftAttachments { account, draft } => {
            spawn_ensure_attachments(core, account, draft);
        }
        Effect::ReloadDraftFromGmail {
            account,
            draft,
            gmail_draft_id,
        } => spawn_reload_draft(core, account, draft, gmail_draft_id),
        Effect::OpenConversation { account, thread } => {
            spawn_effect(core, busy, move |c| async move {
                c.accounts.open_conversation(account, thread).await;
            });
        }
        Effect::FetchWatchedBodies => {
            spawn_effect(core, busy, |c| async move {
                fetch_watched_bodies(&c).await;
            });
        }
        Effect::NetworkChanged { online: true } => {
            core.accounts.on_online();
            spawn_effect(core, busy, |c| async move {
                fetch_watched_bodies(&c).await;
            });
        }
        Effect::RemoveDraftFiles(draft) => {
            spawn_file_cleanup(core, busy, "join remove draft files", move |files| {
                files.remove_draft_dir(&draft);
            });
        }
        Effect::RemoveDraftFilePaths { draft, paths } => {
            spawn_file_cleanup(core, busy, "join remove draft file paths", move |files| {
                files.remove_draft_files(&draft, &paths);
            });
        }
        Effect::RemoveAttachmentFiles(paths) => {
            spawn_file_cleanup(core, busy, "join remove attachment files", move |files| {
                files.remove_attachment_files(&paths);
            });
        }
        Effect::NotifyNewMail {
            account,
            email,
            items,
        } => {
            spawn_effect(core, busy, move |c| async move {
                dispatch_new_mail_notification(&c, account, email, items).await;
            });
        }
    }
}

fn spawn_ensure_attachments(core: &Arc<Core>, account: AccountId, draft: crate::model::DraftId) {
    let core_c = Arc::clone(core);
    let cancel = core.tasks.token();
    core.tasks.spawn_busy(async move {
        if let Some(slot) = core_c.accounts.slot(account)
            && let Some((_, gmail)) = slot.gmail()
            && let Some(res) = cancel
                .run_until_cancelled(download_carried_draft_attachments(
                    &slot,
                    &gmail,
                    draft,
                    GmailPriority::P1,
                ))
                .await
        {
            log_err("download carried draft attachments", res);
        }
    });
}

fn spawn_reload_draft(
    core: &Arc<Core>,
    account: AccountId,
    draft: crate::model::DraftId,
    gmail_draft_id: crate::model::GmailDraftId,
) {
    let core_c = Arc::clone(core);
    let cancel = core.tasks.token();
    core.tasks.spawn_busy(async move {
        if let Some(slot) = core_c.accounts.slot(account)
            && let Some((_, gmail)) = slot.gmail()
        {
            cancel
                .run_until_cancelled(reload_single_draft_from_gmail(
                    &slot,
                    &gmail,
                    draft,
                    &gmail_draft_id,
                    GmailPriority::P2,
                ))
                .await;
        }
    });
}

async fn fetch_watched_bodies(core: &Core) {
    let threads = core.presence.lock().watched_threads();
    if threads.is_empty() {
        return;
    }
    let pairs = core
        .pool
        .read(move |db| {
            let mut out = Vec::with_capacity(threads.len());
            for tid in threads {
                if let Some(row) = db.thread_row(tid)? {
                    out.push((row.account, tid));
                }
            }
            Ok::<_, StoreError>(out)
        })
        .await
        .unwrap_or_default();
    for (account, tid) in pairs {
        core.accounts.open_conversation(account, tid).await;
    }
}

async fn dispatch_new_mail_notification(
    core: &Core,
    account: AccountId,
    email: String,
    items: Vec<NewMailAlert>,
) {
    let muted = core
        .pool
        .read(move |db| db.setting_is_on(Some(account), SettingKey::Muted))
        .await
        .unwrap_or(false);
    let open_threads = core.presence.lock().open_threads();
    core.notifications.notify_new_mail(
        account,
        email,
        items,
        &open_threads,
        muted,
        &core.clock,
        core.platform.as_ref(),
    );
}
