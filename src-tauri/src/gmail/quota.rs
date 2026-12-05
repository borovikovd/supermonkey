use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::wire::Format;

const EPSILON: f64 = 1e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Units(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
}

impl Priority {
    #[must_use]
    pub const fn is_background(self) -> bool {
        matches!(self, Self::P4 | Self::P5 | Self::P6)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaConfig {
    pub capacity: Units,
    pub refill_per_minute: Units,
    pub background_per_minute: Units,
    pub background_reserve: Units,
    pub max_in_flight: usize,
}

impl Default for QuotaConfig {
    fn default() -> Self {
        Self {
            capacity: Units(1000),
            refill_per_minute: Units(4800),
            background_per_minute: Units(4000),
            background_reserve: Units(500),
            max_in_flight: 8,
        }
    }
}

impl QuotaConfig {
    #[must_use]
    pub const fn for_budget(per_minute: Units) -> Self {
        let refill = per_minute.0;
        let bg = refill.saturating_mul(5) / 6;
        let cap = if refill / 4 > 1000 { 1000 } else { refill / 4 };
        let cap = if cap < 200 { 200 } else { cap };
        Self {
            capacity: Units(cap),
            refill_per_minute: Units(refill),
            background_per_minute: Units(bg),
            background_reserve: Units(cap / 2),
            max_in_flight: 8,
        }
    }
}

pub(super) const COST_PROFILE: Units = Units(1);
pub(super) const COST_SEND_AS: Units = Units(1);
pub(super) const COST_LABELS_LIST: Units = Units(1);
pub(super) const COST_FILTERS_LIST: Units = Units(1);
pub(super) const COST_HISTORY: Units = Units(2);
pub(super) const COST_LABEL_CREATE: Units = Units(5);
pub(super) const COST_FILTER_WRITE: Units = Units(5);
pub(super) const COST_DRAFTS_LIST: Units = Units(5);
pub(super) const COST_THREADS_LIST: Units = Units(10);
pub(super) const COST_DRAFT_CREATE: Units = Units(10);
pub(super) const COST_DRAFT_DELETE: Units = Units(10);
pub(super) const COST_DRAFT_UPDATE: Units = Units(15);
pub(super) const COST_TRASH: Units = Units(20);
pub(super) const COST_ATTACHMENT: Units = Units(20);
pub(super) const COST_BATCH_MODIFY: Units = Units(50);
pub(super) const COST_SEND: Units = Units(100);

pub(super) const fn cost_message_get(format: Format) -> Units {
    match format {
        Format::Full => Units(60),
        Format::Metadata | Format::Minimal => Units(20),
    }
}

pub(super) const fn cost_thread_get(format: Format) -> Units {
    match format {
        Format::Full => Units(120),
        Format::Metadata | Format::Minimal => Units(40),
    }
}

#[derive(Debug, Clone)]
pub struct Scheduler {
    config: QuotaConfig,
    accounts: Arc<Mutex<HashMap<String, Arc<AccountScheduler>>>>,
}

impl Scheduler {
    #[must_use]
    pub fn new(config: QuotaConfig) -> Self {
        Self {
            config,
            accounts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[must_use]
    pub fn account(&self, email: &str) -> Arc<AccountScheduler> {
        let key = email.trim().to_ascii_lowercase();
        let mut map = self.accounts.lock();
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(AccountScheduler::new(self.config))),
        )
    }

    pub fn forget(&self, email: &str) {
        self.accounts
            .lock()
            .remove(&email.trim().to_ascii_lowercase());
    }
}

struct Bucket {
    level: f64,
    capacity: f64,
    rate_per_sec: f64,
    updated: Instant,
}

impl Bucket {
    fn new(capacity: Units, per_minute: Units, now: Instant) -> Self {
        let cap = f64::from(capacity.0);
        Self {
            level: cap,
            capacity: cap,
            rate_per_sec: f64::from(per_minute.0) / 60.0,
            updated: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        if elapsed > 0.0 {
            self.level = elapsed
                .mul_add(self.rate_per_sec, self.level)
                .min(self.capacity);
            self.updated = now;
        }
    }

    fn time_until(&self, needed: f64, now: Instant) -> Option<Instant> {
        let deficit = needed - self.level;
        if deficit <= EPSILON {
            return None;
        }
        let secs = if self.rate_per_sec > 0.0 {
            deficit / self.rate_per_sec
        } else {
            60.0
        };
        Some(now + Duration::from_secs_f64(secs.max(0.001)))
    }
}

enum Admit {
    Now,
    WhenSlotFrees,
    At(Instant),
}

struct State {
    config: QuotaConfig,
    bucket: Bucket,
    bg_bucket: Bucket,
    in_flight: usize,
    next_seq: u64,
    queue: BTreeSet<(Priority, u64)>,
}

impl State {
    fn can_admit(&mut self, cost: Units, background: bool, now: Instant) -> Admit {
        if self.in_flight >= self.config.max_in_flight {
            return Admit::WhenSlotFrees;
        }
        self.bucket.refill(now);
        let cost_f = f64::from(cost.0);
        let needed = if background {
            let max_reserve = (self.bucket.capacity - 1.0).max(0.0);
            let reserve = f64::from(self.config.background_reserve.0).min(max_reserve);
            cost_f.min(self.bucket.capacity).max(reserve)
        } else {
            cost_f.min(self.bucket.capacity)
        };
        if let Some(at) = self.bucket.time_until(needed, now) {
            return Admit::At(at);
        }
        if background {
            self.bg_bucket.refill(now);
            if let Some(at) = self
                .bg_bucket
                .time_until(cost_f.min(self.bg_bucket.capacity), now)
            {
                return Admit::At(at);
            }
        }
        Admit::Now
    }
}

pub struct AccountScheduler {
    state: Mutex<State>,
    notify: Notify,
}

impl fmt::Debug for AccountScheduler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountScheduler").finish_non_exhaustive()
    }
}

impl AccountScheduler {
    #[must_use]
    pub fn new(config: QuotaConfig) -> Self {
        let now = Instant::now();
        Self {
            state: Mutex::new(State {
                config,
                bucket: Bucket::new(config.capacity, config.refill_per_minute, now),
                bg_bucket: Bucket::new(
                    config.background_per_minute,
                    config.background_per_minute,
                    now,
                ),
                in_flight: 0,
                next_seq: 0,
                queue: BTreeSet::new(),
            }),
            notify: Notify::new(),
        }
    }

    pub async fn acquire(self: &Arc<Self>, priority: Priority, cost: Units) -> Permit {
        let key = {
            let mut st = self.state.lock();
            st.next_seq = st.next_seq.saturating_add(1);
            let key = (priority, st.next_seq);
            st.queue.insert(key);
            key
        };
        let mut guard = QueueGuard {
            scheduler: Some(Arc::clone(self)),
            key,
        };
        let bg = priority.is_background();
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let wait = {
                let mut st = self.state.lock();
                if st.queue.first() == Some(&key) {
                    match st.can_admit(cost, bg, Instant::now()) {
                        Admit::Now => {
                            st.in_flight += 1;
                            st.bucket.level -= f64::from(cost.0);
                            if bg {
                                st.bg_bucket.level -= f64::from(cost.0);
                            }
                            st.queue.remove(&key);
                            let scheduler =
                                guard.scheduler.take().unwrap_or_else(|| Arc::clone(self));
                            drop(st);
                            self.notify.notify_waiters();
                            return Permit { scheduler };
                        }
                        Admit::At(deadline) => Some(deadline),
                        Admit::WhenSlotFrees => None,
                    }
                } else {
                    None
                }
            };

            match wait {
                Some(deadline) => {
                    tokio::select! {
                        () = &mut notified => {}
                        () = tokio::time::sleep_until(deadline) => {}
                    }
                }
                None => notified.await,
            }
        }
    }

    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.state.lock().in_flight
    }

    #[must_use]
    pub fn bucket_level(&self) -> f64 {
        let mut st = self.state.lock();
        st.bucket.refill(Instant::now());
        st.bucket.level
    }
}

struct QueueGuard {
    scheduler: Option<Arc<AccountScheduler>>,
    key: (Priority, u64),
}

impl Drop for QueueGuard {
    fn drop(&mut self) {
        if let Some(scheduler) = self.scheduler.take() {
            scheduler.state.lock().queue.remove(&self.key);
            scheduler.notify.notify_waiters();
        }
    }
}

pub struct Permit {
    scheduler: Arc<AccountScheduler>,
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit").finish_non_exhaustive()
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        {
            let mut st = self.scheduler.state.lock();
            st.in_flight = st.in_flight.saturating_sub(1);
        }
        self.scheduler.notify.notify_waiters();
    }
}
