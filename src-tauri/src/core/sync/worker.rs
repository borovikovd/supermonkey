use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::domain::{AccountId, GmailThreadId, LabelId, Millis, SendAsAddress, SyncStatus};
use crate::gmail::{Backoff, Format, Gmail, GmailError, LabelType, Priority as GmailPriority};
use crate::store::{Priority as StorePriority, ReadPool, StoreError, WriteTx, Writer};

use super::super::drafts::DraftFiles;
use super::super::events::Effect;
use super::super::network::Network;
use super::super::runtime::{Activity, Clock, Kick, Tasks};
use super::super::writer_state::WriterState;
use super::ingest::{IngestOpts, IngestResult, fetch_and_ingest_thread};
use super::queue::{FetchJob, FetchPriority, FetchQueue, FetchReq};

pub(crate) const RETRYING_THRESHOLD_MS: i64 = 30_000;
const FETCH_CONCURRENCY: usize = 4;

struct SlotState {
    gmail: Option<(u64, Arc<Gmail>)>,
    next_gen: u64,
    first_failure: Option<Millis>,
    current_status: Option<SyncStatus>,
}

impl SlotState {
    fn new(gmail: Option<Arc<Gmail>>) -> Self {
        let (gmail, next_gen) = match gmail {
            Some(g) => (Some((1, g)), 2),
            None => (None, 1),
        };
        Self {
            gmail,
            next_gen,
            first_failure: None,
            current_status: None,
        }
    }

    fn matches_gen(&self, grant_gen: u64) -> bool {
        self.gmail
            .as_ref()
            .is_some_and(|(cur, _)| *cur == grant_gen)
    }
}

pub(crate) struct AccountSlot {
    pub(crate) account: AccountId,
    pub(crate) email: String,
    state: Mutex<SlotState>,
    pub(crate) network: Network,
    pub(crate) tasks: Tasks,
    pub(crate) fetch_queue: FetchQueue,
    pub(crate) poll_kick: Kick,
    pub(crate) mail_ops_kick: Kick,
    pub(crate) draft_ops_kick: Kick,
    pub(crate) outbox_kick: Kick,
    pub(crate) writer: Writer<WriterState>,
    pub(crate) pool: Arc<ReadPool>,
    pub(crate) clock: Clock,
    pub(crate) activity: Activity,
    pub(crate) files: DraftFiles,
}

impl std::fmt::Debug for AccountSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSlot")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl AccountSlot {
    #[expect(
        clippy::too_many_arguments,
        reason = "account slot holds shared runtime dependencies for all per-account workers"
    )]
    #[must_use]
    pub(crate) fn new(
        account: AccountId,
        email: String,
        gmail: Option<Arc<Gmail>>,
        network: Network,
        tasks: Tasks,
        writer: Writer<WriterState>,
        pool: Arc<ReadPool>,
        clock: Clock,
        activity: Activity,
        files: DraftFiles,
    ) -> Self {
        Self {
            account,
            email,
            state: Mutex::new(SlotState::new(gmail)),
            network,
            tasks,
            fetch_queue: FetchQueue::new(),
            poll_kick: Kick::new(),
            mail_ops_kick: Kick::new(),
            draft_ops_kick: Kick::new(),
            outbox_kick: Kick::new(),
            writer,
            pool,
            clock,
            activity,
            files,
        }
    }

    #[must_use]
    pub(crate) fn gmail(&self) -> Option<(u64, Arc<Gmail>)> {
        self.state
            .lock()
            .gmail
            .as_ref()
            .map(|(grant_gen, g)| (*grant_gen, Arc::clone(g)))
    }

    pub(crate) fn set_gmail(&self, next: Arc<Gmail>) -> u64 {
        let mut st = self.state.lock();
        let next_gen = st.next_gen;
        st.next_gen = st.next_gen.saturating_add(1);
        st.gmail = Some((next_gen, next));
        st.first_failure = None;
        next_gen
    }

    #[must_use]
    pub(crate) fn is_online(&self) -> bool {
        self.network.is_online()
    }

    #[cfg(any(test, feature = "fake"))]
    #[must_use]
    pub(crate) fn has_failure(&self) -> bool {
        self.state.lock().first_failure.is_some()
    }

    pub(crate) fn kick_poll(&self) {
        self.poll_kick.wake(&self.activity);
    }

    pub(crate) fn kick_ops(&self) {
        self.mail_ops_kick.wake(&self.activity);
        self.draft_ops_kick.wake(&self.activity);
    }

    pub(crate) fn kick_outbox(&self) {
        self.outbox_kick.wake(&self.activity);
    }

    pub(crate) fn enqueue_fetch(
        &self,
        gmail_id: GmailThreadId,
        format: Format,
        priority: FetchPriority,
    ) {
        self.fetch_queue.enqueue(
            FetchReq {
                gmail_id,
                format,
                priority,
                notify_new_mail: false,
            },
            None,
            &self.activity,
        );
    }

    pub(crate) async fn write_sync<T, F>(&self, what: &'static str, job: F) -> Option<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTx<'_>, &mut WriterState) -> Result<T, StoreError> + Send + 'static,
    {
        match self.writer.call(StorePriority::Sync, job).await {
            Ok(val) => Some(val),
            Err(err) => {
                tracing::warn!(error = %err, "failed to {what}");
                None
            }
        }
    }

    pub(crate) async fn write_bg<T, F>(&self, what: &'static str, job: F) -> Option<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTx<'_>, &mut WriterState) -> Result<T, StoreError> + Send + 'static,
    {
        match self.writer.call(StorePriority::Background, job).await {
            Ok(val) => Some(val),
            Err(err) => {
                tracing::warn!(error = %err, "failed to {what}");
                None
            }
        }
    }

    async fn persist_current_status(self: &Arc<Self>) {
        let slot = Arc::clone(self);
        let acct = self.account;
        self.write_sync("update account sync status", move |tx, _state| {
            let status = slot.state.lock().current_status;
            if let Some(status) = status {
                tx.set_sync_status(acct, status)?;
            }
            Ok(())
        })
        .await;
    }

    pub(crate) async fn report_success(self: &Arc<Self>, grant_gen: u64) {
        let was_retrying = {
            let mut st = self.state.lock();
            if !st.matches_gen(grant_gen) {
                return;
            }
            st.first_failure = None;
            if st.current_status == Some(SyncStatus::Retrying) {
                st.current_status = Some(SyncStatus::Idle);
                true
            } else {
                false
            }
        };
        if was_retrying {
            self.persist_current_status().await;
        }
    }

    pub(crate) async fn set_status(self: &Arc<Self>, status: SyncStatus) {
        {
            let mut st = self.state.lock();
            if st.current_status == Some(status) {
                return;
            }
            st.current_status = Some(status);
        }
        self.persist_current_status().await;
    }

    pub(crate) async fn mark_auth_failed(self: &Arc<Self>, grant_gen: u64) {
        {
            let mut st = self.state.lock();
            if !st.matches_gen(grant_gen) {
                return;
            }
            st.gmail = None;
            st.first_failure = None;
            st.current_status = Some(SyncStatus::NeedsSignin);
        }
        self.fetch_queue.clear();
        let acct = self.account;
        let slot = Arc::clone(self);
        self.write_sync("mark account needs_signin", move |tx, state| {
            let status = slot
                .state
                .lock()
                .current_status
                .unwrap_or(SyncStatus::NeedsSignin);
            if status == SyncStatus::NeedsSignin {
                tx.set_needs_signin(acct, true)?;
                tx.set_sync_status(acct, status)?;
                state.emit(Effect::CancelAccountListings(acct));
            }
            Ok(())
        })
        .await;
    }

    pub(crate) async fn handle_gmail_error(
        self: &Arc<Self>,
        grant_gen: u64,
        err: &GmailError,
        backoff: &mut Backoff,
    ) -> Option<Duration> {
        if err.is_auth_failed() {
            self.mark_auth_failed(grant_gen).await;
            return None;
        }
        self.network.lost_if_unreachable(err);
        if !self.is_online() {
            let mark_offline = {
                let mut st = self.state.lock();
                if !st.matches_gen(grant_gen) {
                    return None;
                }
                st.first_failure = None;
                let changed = st.current_status != Some(SyncStatus::Offline);
                if changed {
                    st.current_status = Some(SyncStatus::Offline);
                }
                changed
            };
            if mark_offline {
                self.persist_current_status().await;
            }
            return None;
        }
        let now = self.clock.now();
        let (show_retrying, spawn_timer) = {
            let mut st = self.state.lock();
            if !st.matches_gen(grant_gen) {
                return None;
            }
            if let Some(first) = st.first_failure {
                let due = now.0.saturating_sub(first.0) >= RETRYING_THRESHOLD_MS;
                let changed = due && st.current_status != Some(SyncStatus::Retrying);
                if changed {
                    st.current_status = Some(SyncStatus::Retrying);
                }
                (changed, false)
            } else {
                st.first_failure = Some(now);
                (false, true)
            }
        };
        if spawn_timer {
            self.spawn_retrying_timer(grant_gen, now);
        }
        if show_retrying {
            self.persist_current_status().await;
        }
        Some(backoff.next_delay(err.retry_after()))
    }

    fn spawn_retrying_timer(self: &Arc<Self>, grant_gen: u64, since: Millis) {
        let slot = Arc::clone(self);
        let cancel = self.tasks.token();
        self.tasks.spawn(async move {
            let dur = Duration::from_millis(u64::try_from(RETRYING_THRESHOLD_MS).unwrap_or(30_000));
            let sleep = slot.clock.sleep(dur);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = sleep => {}
            }
            let _busy = slot.activity.enter();
            let write_retrying = slot.is_online() && {
                let mut st = slot.state.lock();
                let still = st.matches_gen(grant_gen)
                    && st.first_failure == Some(since)
                    && st.current_status != Some(SyncStatus::Retrying);
                if still {
                    st.current_status = Some(SyncStatus::Retrying);
                }
                still
            };
            if write_retrying {
                slot.persist_current_status().await;
            }
        });
    }
}

pub(crate) fn spawn_fetch_workers(slot: &Arc<AccountSlot>, tasks: &Tasks) {
    for _ in 0..FETCH_CONCURRENCY {
        let s = Arc::clone(slot);
        let cancel = tasks.token();
        tasks.spawn(async move {
            while let Some(job) = s.fetch_queue.pop(&cancel).await {
                let Some(settled) = fetch_one(&s, &job, &cancel).await else {
                    s.fetch_queue.finish(job, false);
                    return;
                };
                s.fetch_queue.finish(job, settled);
            }
        });
    }
}

async fn fetch_one(
    slot: &Arc<AccountSlot>,
    job: &FetchJob,
    cancel: &CancellationToken,
) -> Option<bool> {
    if !slot.is_online() {
        return Some(false);
    }
    let Some((grant_gen, gmail)) = slot.gmail() else {
        return Some(false);
    };
    let opts = IngestOpts {
        format: job.format,
        priority: job.priority.gmail(),
        notify_new_mail: job.notify_new_mail,
        save_attachments: true,
    };
    let res = cancel
        .run_until_cancelled(fetch_and_ingest_thread(slot, &gmail, &job.gmail_id, opts))
        .await?;
    match res {
        Ok(ingest) => {
            handle_fetch_success(slot, &gmail, grant_gen, ingest, cancel).await;
            Some(true)
        }
        Err(err) => {
            slot.network.lost_if_unreachable(&err);
            if err.is_auth_failed() {
                slot.mark_auth_failed(grant_gen).await;
                return Some(false);
            }
            if !slot.is_online() {
                slot.set_status(SyncStatus::Offline).await;
            }
            Some(!err.is_transient())
        }
    }
}

async fn handle_fetch_success(
    slot: &Arc<AccountSlot>,
    gmail: &Gmail,
    grant_gen: u64,
    ingest: IngestResult,
    cancel: &CancellationToken,
) {
    slot.report_success(grant_gen).await;
    if ingest.unknown_labels
        && let Some(res) = cancel
            .run_until_cancelled(refresh_labels_guarded(slot, gmail, GmailPriority::P2))
            .await
    {
        super::super::log_err("refresh unknown labels", res);
    }
    if !ingest.alerts.is_empty() {
        let acct = slot.account;
        let email = slot.email.clone();
        let alerts = ingest.alerts;
        slot.write_sync("emit new mail alerts", move |_tx, state| {
            state.emit(Effect::NotifyNewMail {
                account: acct,
                email,
                items: alerts,
            });
            Ok(())
        })
        .await;
    }
}

pub(crate) async fn refresh_labels_and_send_as(
    slot: &AccountSlot,
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<(), GmailError> {
    refresh_labels_guarded(slot, gmail, priority).await?;
    if let Err(err) = refresh_send_as_guarded(slot, gmail, priority).await {
        tracing::debug!(error = %err, "send-as refresh skipped");
    }
    Ok(())
}

pub(crate) async fn refresh_labels_guarded(
    slot: &AccountSlot,
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<(), GmailError> {
    let acct = slot.account;
    let start_gen = slot
        .write_sync("read labels gen", move |_tx, state| {
            Ok(state.freshness.labels_gen(acct))
        })
        .await
        .unwrap_or(0);
    let labels = gmail.list_labels(priority).await?;
    let mapped: Vec<(LabelId, String, bool)> = labels
        .into_iter()
        .map(|l| (l.id, l.name, l.kind == LabelType::System))
        .collect();
    slot.write_sync("sync labels", move |tx, state| {
        if state.freshness.labels_gen(acct) != start_gen {
            return Ok(());
        }
        tx.sync_labels(acct, &mapped)?;
        state.freshness.bump_labels(acct);
        Ok(())
    })
    .await;
    Ok(())
}

pub(crate) async fn refresh_send_as_guarded(
    slot: &AccountSlot,
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<(), GmailError> {
    let acct = slot.account;
    let start_gen = slot
        .write_sync("read send_as gen", move |_tx, state| {
            Ok(state.freshness.send_as_gen(acct))
        })
        .await
        .unwrap_or(0);
    let send_as = gmail.list_send_as(priority).await?;
    let mapped: Vec<SendAsAddress> = send_as
        .into_iter()
        .map(|s| SendAsAddress {
            email: s.email,
            display_name: s.display_name,
            primary: s.is_primary,
        })
        .collect();
    slot.write_sync("sync send-as addresses", move |tx, state| {
        if state.freshness.send_as_gen(acct) != start_gen {
            return Ok(());
        }
        if let Some(rec) = tx.read().account(acct)? {
            let name = mapped
                .iter()
                .find(|s| s.primary && !s.display_name.trim().is_empty())
                .or_else(|| mapped.iter().find(|s| !s.display_name.trim().is_empty()))
                .map_or(rec.display_name.as_str(), |s| s.display_name.as_str());
            tx.set_profile(acct, name, &mapped)?;
        }
        state.freshness.bump_send_as(acct);
        Ok(())
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use super::*;
    use crate::core::events::EffectBus;
    use crate::core::writer_state::{ChangeNotifier, Presence};
    use crate::domain::Rev;
    use crate::gmail::{
        HttpClient, OAuthConfig, Outcome, QuotaConfig, RefreshToken, Scheduler, Tokens,
    };
    use crate::store::open_writer;

    fn test_gmail(http: &HttpClient, sched: &Scheduler) -> Arc<Gmail> {
        let oauth = OAuthConfig {
            client_id: "c".to_owned(),
            client_secret: "s".to_owned(),
            auth_url: "http://127.0.0.1:1/auth".to_owned(),
            token_url: "http://127.0.0.1:1/token".to_owned(),
            revoke_url: "http://127.0.0.1:1/revoke".to_owned(),
        };
        let tokens = Tokens::new(http.clone(), oauth, RefreshToken::new("rt"), None);
        Arc::new(
            Gmail::new(
                http.clone(),
                "http://127.0.0.1:1",
                tokens,
                sched.account("a@x.test"),
            )
            .unwrap(),
        )
    }

    struct TestSlotFixture {
        _dir: tempfile::TempDir,
        http: HttpClient,
        sched: Scheduler,
        tasks: Tasks,
        writer: Writer<WriterState>,
        slot: Arc<AccountSlot>,
    }

    fn test_slot() -> TestSlotFixture {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("slot.db");
        drop(open_writer(&db_path).unwrap());
        let pool = Arc::new(ReadPool::open(&db_path, NonZeroUsize::new(1).unwrap()).unwrap());
        let clock = Clock::manual(Millis(1_000));
        let activity = Activity::new();
        let (bus, _rx) = EffectBus::new(activity.clone());
        let presence = Arc::new(Mutex::new(Presence::default()));
        let notifier = ChangeNotifier::new(Rev(0));
        let writer = Writer::start(
            &db_path,
            WriterState::new(clock.clone(), bus.clone(), presence, notifier.clone()),
            WriterState::on_commit,
            WriterState::on_rollback,
        )
        .unwrap();
        let http = HttpClient::new().unwrap();
        let sched = Scheduler::new(QuotaConfig::default());
        let network = Network::new(
            "http://127.0.0.1:1",
            http.clone(),
            bus,
            notifier,
            clock.clone(),
            activity.clone(),
        );
        let tasks = Tasks::new(activity.clone());
        let slot = Arc::new(AccountSlot::new(
            AccountId(1),
            "a@x.test".to_owned(),
            Some(test_gmail(&http, &sched)),
            network,
            tasks.clone(),
            writer.clone(),
            pool,
            clock,
            activity,
            DraftFiles::new(dir.path()),
        ));
        TestSlotFixture {
            _dir: dir,
            http,
            sched,
            tasks,
            writer,
            slot,
        }
    }

    #[tokio::test]
    async fn stale_grant_error_does_not_poison_newer_grant_health() {
        let fx = test_slot();
        let (gen1, _) = fx.slot.gmail().unwrap();
        let gen2 = fx.slot.set_gmail(test_gmail(&fx.http, &fx.sched));
        assert!(gen2 > gen1, "set_gmail advances grant generation");

        let mut backoff = Backoff::new();
        let err = GmailError {
            outcome: Outcome::ServerError { status: 503 },
            detail: "backend error".to_owned(),
        };
        let delay = fx.slot.handle_gmail_error(gen1, &err, &mut backoff).await;
        assert_eq!(delay, None, "stale grant transient error is ignored");
        assert!(
            !fx.slot.has_failure(),
            "stale grant error must not arm first_failure on newer grant"
        );
        fx.slot.mark_auth_failed(gen1).await;
        assert_eq!(
            fx.slot.gmail().map(|(g, _)| g),
            Some(gen2),
            "stale mark_auth_failed leaves newer grant installed"
        );

        fx.slot.mark_auth_failed(gen2).await;
        assert!(
            fx.slot.gmail().is_none(),
            "active mark_auth_failed clears grant"
        );
        let gen3 = fx.slot.set_gmail(test_gmail(&fx.http, &fx.sched));
        assert!(
            gen3 > gen2,
            "grant generation stays monotonic across sign-out"
        );

        let active_delay = fx.slot.handle_gmail_error(gen3, &err, &mut backoff).await;
        assert!(active_delay.is_some(), "active grant error schedules retry");
        assert!(
            fx.slot.has_failure(),
            "active grant error records first_failure"
        );
        fx.slot.report_success(gen3).await;
        assert!(
            !fx.slot.has_failure(),
            "active grant report_success clears first_failure"
        );

        fx.tasks.stop().await;
        fx.writer.stop().await.unwrap();
    }
}
