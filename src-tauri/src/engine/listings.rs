use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::db::ReadPool;
use crate::gmail::{
    Backoff, Format, Gmail, GmailError, Outcome, Priority as GmailPriority, ThreadQuery,
};
use crate::model::ipc::{DbChanged, ListQuery};
use crate::model::query::{Query, gmail_query};
use crate::model::{AccountId, GmailListing, GmailThreadId, PageToken, SystemLabel, ThreadId};

use super::core::SyncEnv;
use super::runtime::{Busy, Kick, Tasks, TrackedSleep};
use super::sync::AccountManager;
use super::sync::ingest::{IngestOpts, fetch_and_ingest_thread};
use super::sync::worker::AccountSlot;

const LISTING_PAGE_SIZE: u32 = 15;
const LISTING_FETCH_CONCURRENCY: usize = 4;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ListingState {
    pub(crate) remote_hits: Vec<ThreadId>,
    pub(crate) searching: bool,
    pub(crate) more: bool,
}

struct ActiveListing {
    account: AccountId,
    cancel: CancellationToken,
    more: Kick,
    state: ListingState,
    seen_hits: HashSet<ThreadId>,
}

#[derive(Clone)]
pub(crate) struct ListingManager {
    inner: Arc<ListingInner>,
}

struct ListingInner {
    accounts: AccountManager,
    env: Arc<SyncEnv>,
    tasks: Tasks,
    active: Mutex<HashMap<ListQuery, ActiveListing>>,
}

impl std::fmt::Debug for ListingManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListingManager").finish_non_exhaustive()
    }
}

impl ListingManager {
    #[must_use]
    pub(crate) fn new(accounts: AccountManager, env: Arc<SyncEnv>, tasks: Tasks) -> Self {
        Self {
            inner: Arc::new(ListingInner {
                accounts,
                env,
                tasks,
                active: Mutex::new(HashMap::new()),
            }),
        }
    }

    #[must_use]
    pub(crate) fn state_for(&self, key: &ListQuery) -> ListingState {
        self.inner
            .active
            .lock()
            .get(key)
            .map_or_default(|e| e.state.clone())
    }

    pub(crate) fn watch(&self, key: ListQuery) {
        let should_run = match &key {
            ListQuery::Search { .. } => true,
            ListQuery::View { view, .. } => view.has_gmail_listing(),
        };
        if !should_run {
            return;
        }
        let account = key.account();
        let cancel = self.inner.tasks.token().child_token();
        let more = Kick::new();
        {
            let mut map = self.inner.active.lock();
            if map.contains_key(&key) {
                return;
            }
            map.insert(
                key.clone(),
                ActiveListing {
                    account,
                    cancel: cancel.clone(),
                    more: more.clone(),
                    state: ListingState::default(),
                    seen_hits: HashSet::new(),
                },
            );
        }
        // Arm search debounce or initial view Busy synchronously before spawn
        // so advancing a manual clock or calling wait_idle cannot beat startup.
        let start = match &key {
            ListQuery::Search { .. } => ListingStart::Debounce(
                self.inner
                    .env
                    .clock
                    .sleep_tracked(SEARCH_DEBOUNCE, &self.inner.env.activity),
            ),
            ListQuery::View { .. } => ListingStart::Immediate(self.inner.env.activity.enter()),
        };
        let inner = Arc::clone(&self.inner);
        self.inner.tasks.spawn(async move {
            run_listing(inner, key, account, more, cancel, start).await;
        });
    }

    pub(crate) fn more_results(&self, key: &ListQuery) {
        if let Some(entry) = self.inner.active.lock().get(key)
            && entry.state.more
        {
            entry.more.wake(&self.inner.env.activity);
        }
    }

    pub(crate) fn unwatch(&self, key: &ListQuery) {
        let entry = self.inner.active.lock().remove(key);
        if let Some(entry) = entry {
            entry.cancel.cancel();
        }
    }

    pub(crate) fn cancel_account(&self, account: AccountId) {
        let mut changed = false;
        self.inner.active.lock().retain(|_, entry| {
            if entry.account == account {
                entry.cancel.cancel();
                changed |= entry.state.searching || entry.state.more;
                false
            } else {
                true
            }
        });
        if changed {
            let _seq = self.inner.env.notifier.emit(DbChanged {
                lists: vec![account],
                ..DbChanged::default()
            });
        }
    }

    pub(crate) fn reset(&self) {
        let all = std::mem::take(&mut *self.inner.active.lock());
        for (_, entry) in all {
            entry.cancel.cancel();
        }
    }
}

enum ListingStart {
    Debounce(TrackedSleep),
    Immediate(Busy),
}

struct CloseKick<'a>(&'a Kick);

impl Drop for CloseKick<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

enum RemoteQuery {
    Search { q: String, include_spam_trash: bool },
    View(GmailListing),
}

fn mutate_listing(
    inner: &ListingInner,
    key: &ListQuery,
    account: AccountId,
    update: impl FnOnce(&mut ActiveListing) -> bool,
) {
    let changed = {
        let mut map = inner.active.lock();
        map.get_mut(key).is_some_and(update)
    };
    if changed {
        let _seq = inner.env.notifier.emit(DbChanged {
            lists: vec![account],
            ..DbChanged::default()
        });
    }
}

fn set_listing_flags(
    inner: &ListingInner,
    key: &ListQuery,
    account: AccountId,
    searching: bool,
    more: bool,
) {
    mutate_listing(inner, key, account, |entry| {
        let diff = entry.state.searching != searching || entry.state.more != more;
        entry.state.searching = searching;
        entry.state.more = more;
        diff
    });
}

#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::too_many_arguments,
    reason = "pagination loop handles search debounce, offline pause/resume, auth failures, and MoreResults"
)]
async fn run_listing(
    inner: Arc<ListingInner>,
    key: ListQuery,
    account: AccountId,
    more: Kick,
    cancel: CancellationToken,
    start: ListingStart,
) {
    let _close_more = CloseKick(&more);
    let (remote_query, mut wake_busy) = match (&key, start) {
        (ListQuery::Search { query, .. }, ListingStart::Debounce(sleep)) => {
            let wake = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                busy = sleep => busy,
            };
            let gmail_q = gmail_query(query);
            if gmail_q.trim().is_empty() {
                set_listing_flags(&inner, &key, account, false, false);
                return;
            }
            let parsed = Query::parse_search(query, &inner.env.clock.local_now());
            (
                RemoteQuery::Search {
                    q: gmail_q,
                    include_spam_trash: parsed.looks_in_trash(),
                },
                wake,
            )
        }
        (ListQuery::View { view, .. }, ListingStart::Immediate(busy)) => {
            match view.clone().into_gmail_listing() {
                Some(listing) => (RemoteQuery::View(listing), Some(busy)),
                None => return,
            }
        }
        _ => return,
    };

    let mut page_token: Option<PageToken> = None;
    let mut online_rx = inner.env.network.subscribe();
    let mut backoff = Backoff::new();
    let mut more_guard = None;

    loop {
        if cancel.is_cancelled() {
            return;
        }
        if !inner.env.network.is_online() {
            set_listing_flags(&inner, &key, account, false, page_token.is_some());
            drop(wake_busy.take());
            drop(more_guard.take());
            if !wait_for_online(&mut online_rx, &cancel).await {
                return;
            }
            continue;
        }

        let Some(slot) = inner.accounts.slot(account) else {
            return;
        };
        let Some((grant_gen, gmail)) = slot.gmail() else {
            set_listing_flags(&inner, &key, account, false, false);
            return;
        };

        let busy = inner.env.activity.enter();
        drop(wake_busy.take());
        drop(more_guard.take());
        set_listing_flags(&inner, &key, account, true, page_token.is_some());

        let Some(loaded) = cancel
            .run_until_cancelled(load_listing_page(
                &slot,
                &gmail,
                &remote_query,
                page_token.as_ref(),
            ))
            .await
        else {
            return;
        };

        let page = match loaded {
            Ok(p) => p,
            Err(err) if err.is_auth_failed() => {
                slot.mark_auth_failed(grant_gen).await;
                return;
            }
            Err(err) if err.outcome == Outcome::Offline || !inner.env.network.is_online() => {
                inner.env.network.lost_if_unreachable(&err);
                set_listing_flags(&inner, &key, account, false, page_token.is_some());
                drop(busy);
                if !wait_for_online(&mut online_rx, &cancel).await {
                    return;
                }
                continue;
            }
            Err(err) if err.is_transient() => {
                drop(busy);
                let pause = inner
                    .env
                    .clock
                    .sleep_tracked(backoff.next_delay(err.retry_after()), &inner.env.activity);
                wake_busy = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    b = pause => b,
                };
                continue;
            }
            Err(_) => {
                set_listing_flags(&inner, &key, account, false, page_token.is_some());
                return;
            }
        };
        backoff.reset();

        page_token = page.next;
        let has_more = page_token.is_some();
        let new_hits = page.hits;
        mutate_listing(&inner, &key, account, |entry| {
            let mut diff = entry.state.searching || entry.state.more != has_more;
            entry.state.searching = false;
            entry.state.more = has_more;
            for tid in new_hits {
                if entry.seen_hits.insert(tid) {
                    entry.state.remote_hits.push(tid);
                    diff = true;
                }
            }
            diff
        });
        drop(busy);
        if !has_more {
            return;
        }
        let Some(guard) = more.wait(&inner.env.activity, &cancel).await else {
            return;
        };
        more_guard = Some(guard);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "maps search, query view, and label view listings to Gmail threads.list parameters"
)]
async fn fetch_listing_page(
    gmail: &Gmail,
    pool: &Arc<ReadPool>,
    account: AccountId,
    query: &RemoteQuery,
    page_token: Option<&PageToken>,
) -> Result<crate::gmail::ThreadPage, GmailError> {
    match query {
        RemoteQuery::Search {
            q,
            include_spam_trash,
        } => {
            gmail
                .list_threads(
                    ThreadQuery {
                        q: Some(q.as_str()),
                        label_id: None,
                        include_spam_trash: *include_spam_trash,
                        max_results: Some(LISTING_PAGE_SIZE),
                        page_token,
                    },
                    GmailPriority::P3,
                )
                .await
        }
        RemoteQuery::View(GmailListing::Query(q)) => {
            gmail
                .list_threads(
                    ThreadQuery {
                        q: (!q.is_empty()).then_some(q),
                        label_id: None,
                        include_spam_trash: false,
                        max_results: Some(LISTING_PAGE_SIZE),
                        page_token,
                    },
                    GmailPriority::P3,
                )
                .await
        }
        RemoteQuery::View(GmailListing::Label {
            label,
            include_spam_trash,
        }) => {
            let owned_gid;
            let wire_label = if SystemLabel::is_system_id(label.as_str()) {
                label
            } else {
                let label_id = label.clone();
                let found = pool
                    .read(move |db| db.label_by_id(account, &label_id))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|l| l.gmail_id);
                let Some(gid) = found else {
                    return Ok(crate::gmail::ThreadPage::default());
                };
                owned_gid = gid;
                &owned_gid
            };
            gmail
                .list_threads(
                    ThreadQuery {
                        q: None,
                        label_id: Some(wire_label),
                        include_spam_trash: *include_spam_trash,
                        max_results: Some(LISTING_PAGE_SIZE),
                        page_token,
                    },
                    GmailPriority::P3,
                )
                .await
        }
    }
}

fn spawn_listing_fetch(
    in_flight: &mut tokio::task::JoinSet<(usize, Result<Option<ThreadId>, GmailError>)>,
    slot: &Arc<AccountSlot>,
    gmail: &Arc<Gmail>,
    (idx, gtid): (usize, GmailThreadId),
) {
    let slot = Arc::clone(slot);
    let gmail = Arc::clone(gmail);
    in_flight.spawn(async move {
        let res = fetch_and_ingest_thread(
            &slot,
            &gmail,
            &gtid,
            IngestOpts {
                format: Format::Metadata,
                priority: GmailPriority::P3,
                notify_new_mail: false,
                save_attachments: false,
            },
        )
        .await
        .map(|r| r.thread_id);
        (idx, res)
    });
}

struct LoadedPage {
    hits: Vec<ThreadId>,
    next: Option<PageToken>,
}

async fn load_listing_page(
    slot: &Arc<AccountSlot>,
    gmail: &Arc<Gmail>,
    query: &RemoteQuery,
    page_token: Option<&PageToken>,
) -> Result<LoadedPage, GmailError> {
    let page = fetch_listing_page(gmail, &slot.env.pool, slot.account, query, page_token).await?;
    let acct = slot.account;
    let ids: Vec<GmailThreadId> = page.threads.into_iter().map(|t| t.id).collect();
    let (mut resolved, missing) = slot
        .env
        .pool
        .read(move |db| {
            let mut resolved = vec![None; ids.len()];
            let mut missing = Vec::new();
            for (idx, gtid) in ids.into_iter().enumerate() {
                if let Some(tid) = db.thread_by_gmail(acct, &gtid)? {
                    if let Some(cell) = resolved.get_mut(idx) {
                        *cell = Some(tid);
                    }
                } else {
                    missing.push((idx, gtid));
                }
            }
            Ok::<_, crate::db::StoreError>((resolved, missing))
        })
        .await
        .unwrap_or_default();

    let mut pending = missing.into_iter();
    let mut in_flight = tokio::task::JoinSet::new();
    for item in pending.by_ref().take(LISTING_FETCH_CONCURRENCY) {
        spawn_listing_fetch(&mut in_flight, slot, gmail, item);
    }
    while let Some(joined) = in_flight.join_next().await {
        if let Ok((idx, res)) = joined {
            match res {
                Ok(tid) => {
                    if let Some(cell) = resolved.get_mut(idx) {
                        *cell = tid;
                    }
                }
                Err(err) if err.is_transient() || err.is_auth_failed() => return Err(err),
                Err(_) => {}
            }
        }
        if let Some(item) = pending.next() {
            spawn_listing_fetch(&mut in_flight, slot, gmail, item);
        }
    }

    Ok(LoadedPage {
        hits: resolved.into_iter().flatten().collect(),
        next: page.next_page_token,
    })
}

async fn wait_for_online(
    rx: &mut tokio::sync::watch::Receiver<bool>,
    cancel: &CancellationToken,
) -> bool {
    loop {
        if *rx.borrow_and_update() {
            return true;
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return false,
            res = rx.changed() => {
                if res.is_err() {
                    return false;
                }
            }
        }
    }
}
