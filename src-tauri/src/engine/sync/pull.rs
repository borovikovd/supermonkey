use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::db::StoreError;
use crate::gmail::{
    Backoff, Format, Gmail, GmailError, Outcome, Priority as GmailPriority, ThreadQuery,
};
use crate::model::{GmailMessageId, GmailThreadId, HistoryId, SyncStatus, SystemLabel, ThreadId};

use super::super::events::{Effect, NewMailAlert};
use super::drafts::reconcile_drafts_with_gmail;
use super::ingest::{IngestOpts, IngestResult, fetch_and_ingest_thread, sighting_from_wire};
use super::manager::paginate;
use super::ops::wait_kick;
use super::queue::{FetchPriority, FetchReq};
use super::worker::{AccountSlot, refresh_labels_and_send_as, refresh_labels_guarded};

pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(45);
pub(crate) const SLEEP_JUMP_THRESHOLD_MS: i64 = 135_000;
const CONTACTS_BACKFILL_MAX: usize = 250;

#[expect(
    clippy::too_many_lines,
    reason = "sync loop manages polling timer, sleep-jump detection, connect/incremental dispatch, and backoff"
)]
pub(crate) async fn run_sync_loop(slot: Arc<AccountSlot>, cancel: CancellationToken) {
    let mut backoff = Backoff::new();
    let mut wait: Option<Duration> = None;
    let mut last_wall = slot.clock.now();
    let mut backfill_queued = false;
    let mut pending_alerts: Vec<NewMailAlert> = Vec::new();

    loop {
        if cancel.is_cancelled() {
            return;
        }
        let Some(guard) = wait_kick(&slot.poll_kick, &slot, &mut wait, &cancel).await else {
            return;
        };

        let now = slot.clock.now();
        let jumped = now.0.saturating_sub(last_wall.0) >= SLEEP_JUMP_THRESHOLD_MS;
        last_wall = now;
        if jumped {
            slot.write_sync("kick snooze after wall clock jump", |_tx, state| {
                state.emit(Effect::KickSnooze);
                Ok(())
            })
            .await;
        }

        if !slot.is_online() {
            slot.set_status(SyncStatus::Offline).await;
            drop(guard);
            continue;
        }
        let Some((grant_gen, gmail)) = slot.gmail() else {
            pending_alerts.clear();
            drop(guard);
            continue;
        };

        let acct = slot.account;
        let Some(acct_row) = slot
            .pool
            .read(move |db| db.account(acct))
            .await
            .ok()
            .flatten()
        else {
            drop(guard);
            return;
        };

        let maybe_result = if acct_row.connected {
            cancel
                .run_until_cancelled(run_incremental_poll(
                    &slot,
                    &gmail,
                    acct_row.history_id,
                    &mut pending_alerts,
                    &cancel,
                ))
                .await
        } else {
            pending_alerts.clear();
            let res = cancel
                .run_until_cancelled(run_connect_sync(
                    &slot,
                    &gmail,
                    acct_row.history_id,
                    &mut pending_alerts,
                    &cancel,
                ))
                .await;
            if matches!(&res, Some(Ok(()))) && !backfill_queued {
                backfill_queued = true;
                spawn_contacts_backfill(Arc::clone(&slot), Arc::clone(&gmail));
            }
            res
        };

        let Some(result) = maybe_result else {
            drop(guard);
            return;
        };

        wait =
            settle_sync_result(&slot, grant_gen, result, &mut backoff, &mut pending_alerts).await;
        drop(guard);
    }
}

async fn settle_sync_result(
    slot: &Arc<AccountSlot>,
    grant_gen: u64,
    result: Result<(), GmailError>,
    backoff: &mut Backoff,
    pending_alerts: &mut Vec<NewMailAlert>,
) -> Option<Duration> {
    match result {
        Ok(()) => {
            backoff.reset();
            slot.report_success(grant_gen).await;
            slot.set_status(SyncStatus::Idle).await;
            Some(POLL_INTERVAL)
        }
        Err(_) if slot.gmail().is_none() => {
            pending_alerts.clear();
            None
        }
        Err(err) => {
            let next = slot.handle_gmail_error(grant_gen, &err, backoff).await;
            if next.is_none() && slot.is_online() && slot.gmail().is_some() {
                Some(POLL_INTERVAL)
            } else {
                next
            }
        }
    }
}

async fn ensure_connect_history(
    slot: &AccountSlot,
    gmail: &Gmail,
    existing_history: Option<HistoryId>,
) -> Result<HistoryId, GmailError> {
    if let Some(h) = existing_history {
        return Ok(h);
    }
    let h = gmail.get_profile(GmailPriority::P2).await?.history_id;
    let acct = slot.account;
    slot.write_sync("persist initial history cursor", move |tx, _| {
        tx.set_history(acct, h)
    })
    .await;
    Ok(h)
}

async fn threads_needing_bodies_in_scope(
    slot: &AccountSlot,
    want: HashSet<GmailThreadId>,
) -> (Vec<GmailThreadId>, HashSet<GmailThreadId>) {
    if want.is_empty() {
        return (Vec::new(), want);
    }
    let acct = slot.account;
    slot.pool
        .read(move |db| {
            let scoped: Vec<(ThreadId, GmailThreadId)> = db
                .thread_sync_states(acct)?
                .into_iter()
                .filter(|s| want.contains(&s.gmail_id))
                .map(|s| (s.id, s.gmail_id))
                .collect();
            let tids: Vec<ThreadId> = scoped.iter().map(|(tid, _)| *tid).collect();
            let missing = db.threads_needing_bodies(&tids)?;
            let needing = scoped
                .into_iter()
                .filter_map(|(tid, gtid)| missing.contains(&tid).then_some(gtid))
                .collect();
            Ok::<_, StoreError>((needing, want))
        })
        .await
        .unwrap_or_default()
}

async fn enqueue_missing_bodies(
    slot: &AccountSlot,
    want: HashSet<GmailThreadId>,
    priority: FetchPriority,
) -> HashSet<GmailThreadId> {
    let (needing, want) = threads_needing_bodies_in_scope(slot, want).await;
    for id in needing {
        slot.enqueue_fetch(id, Format::Full, priority);
    }
    want
}

async fn enqueue_missing_bodies_tracked(
    slot: &AccountSlot,
    want: HashSet<GmailThreadId>,
    priority: FetchPriority,
) -> HashSet<GmailThreadId> {
    let (needing, _) = threads_needing_bodies_in_scope(slot, want).await;
    let mut queued = HashSet::with_capacity(needing.len());
    for id in needing {
        slot.enqueue_fetch(id.clone(), Format::Full, priority);
        queued.insert(id);
    }
    queued
}

async fn known_thread_ids(slot: &AccountSlot) -> HashSet<GmailThreadId> {
    let acct = slot.account;
    slot.pool
        .read(move |db| db.thread_sync_states(acct))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.gmail_id)
        .collect()
}

fn collect_secondary_scope(
    inbox_set: &HashSet<GmailThreadId>,
    draft_threads: Vec<GmailThreadId>,
    starred_ids: Vec<GmailThreadId>,
    sent_ids: Vec<GmailThreadId>,
) -> (Vec<GmailThreadId>, HashSet<GmailThreadId>) {
    let mut secondary_scope = Vec::new();
    let mut seen = HashSet::new();
    for id in draft_threads.into_iter().chain(starred_ids).chain(sent_ids) {
        if !inbox_set.contains(&id) && seen.insert(id.clone()) {
            secondary_scope.push(id);
        }
    }
    (secondary_scope, seen)
}

async fn run_connect_sync(
    slot: &Arc<AccountSlot>,
    gmail: &Gmail,
    existing_history: Option<HistoryId>,
    pending_alerts: &mut Vec<NewMailAlert>,
    cancel: &CancellationToken,
) -> Result<(), GmailError> {
    slot.set_status(SyncStatus::Syncing).await;
    let start_history = ensure_connect_history(slot, gmail, existing_history).await?;
    refresh_labels_and_send_as(slot, gmail, GmailPriority::P2).await?;

    let inbox_ids = list_inbox_thread_ids(gmail, GmailPriority::P2).await?;
    let known = known_thread_ids(slot).await;
    fetch_batch_required(
        slot,
        inbox_ids.iter().filter(|id| !known.contains(*id)).cloned(),
        FetchPriority::ConnectInbox,
        cancel,
    )
    .await?;
    if cancel.is_cancelled() {
        return Ok(());
    }
    let inbox_set: HashSet<GmailThreadId> = inbox_ids.into_iter().collect();
    let inbox_set = enqueue_missing_bodies(slot, inbox_set, FetchPriority::ConnectSecondary).await;

    let draft_threads = reconcile_drafts_with_gmail(slot, gmail, GmailPriority::P4).await?;
    let (starred_ids, sent_ids) =
        list_starred_and_recent_sent_thread_ids(gmail, GmailPriority::P5).await?;
    let (secondary_ordered, secondary_set) =
        collect_secondary_scope(&inbox_set, draft_threads, starred_ids, sent_ids);

    fetch_batch_required(
        slot,
        secondary_ordered
            .into_iter()
            .filter(|id| !known.contains(id)),
        FetchPriority::ConnectSecondary,
        cancel,
    )
    .await?;
    if cancel.is_cancelled() {
        return Ok(());
    }
    let _ = enqueue_missing_bodies(slot, secondary_set, FetchPriority::ConnectSecondary).await;

    let acct = slot.account;
    slot.write_sync("mark account connected", move |tx, _| {
        tx.set_history(acct, start_history)?;
        tx.set_connected(acct, true)
    })
    .await;

    run_incremental_poll(slot, gmail, Some(start_history), pending_alerts, cancel).await
}

struct HistoryChanges {
    newest_history: HistoryId,
    changed_threads: Vec<GmailThreadId>,
    seen_threads: HashSet<GmailThreadId>,
    deleted_msgs: Vec<GmailMessageId>,
}

async fn fetch_history_pages(
    gmail: &Gmail,
    start_id: HistoryId,
) -> Result<Option<(HistoryId, Vec<crate::gmail::HistoryRecord>)>, GmailError> {
    let mut page_token = None;
    let mut records = Vec::new();
    let mut newest = start_id;
    loop {
        let page = match gmail
            .list_history(start_id, page_token.as_ref(), GmailPriority::P2)
            .await
        {
            Ok(p) => p,
            Err(err) if err.outcome == Outcome::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if let Some(h) = page.history_id
            && h > newest
        {
            newest = h;
        }
        records.extend(page.history);
        page_token = page.next_page_token;
        if page_token.is_none() {
            break;
        }
    }
    Ok(Some((newest, records)))
}

async fn collect_history_changes(
    slot: &AccountSlot,
    gmail: &Gmail,
    start_id: HistoryId,
) -> Result<Option<HistoryChanges>, GmailError> {
    let Some((newest_history, records)) = fetch_history_pages(gmail, start_id).await? else {
        return Ok(None);
    };
    let mut changed_threads = Vec::new();
    let mut seen_threads = HashSet::new();
    let mut deleted_msgs = Vec::new();

    for rec in records {
        for item in rec
            .messages_added
            .into_iter()
            .chain(rec.labels_added)
            .chain(rec.labels_removed)
        {
            if let Some(gtid) = item.message.thread_id
                && seen_threads.insert(gtid.clone())
            {
                changed_threads.push(gtid);
            }
        }
        for item in rec.messages_deleted {
            deleted_msgs.push(item.message.id);
            if let Some(gtid) = item.message.thread_id
                && seen_threads.insert(gtid.clone())
            {
                changed_threads.push(gtid);
            }
        }
    }

    let acct = slot.account;
    for gtid in slot
        .pool
        .read(move |db| db.owed_threads(acct))
        .await
        .unwrap_or_default()
    {
        if seen_threads.insert(gtid.clone()) {
            changed_threads.push(gtid);
        }
    }

    Ok(Some(HistoryChanges {
        newest_history,
        changed_threads,
        seen_threads,
        deleted_msgs,
    }))
}

async fn enqueue_full_if_missing_body(
    slot: &AccountSlot,
    gmail_tid: GmailThreadId,
    ingest: &IngestResult,
) {
    if !ingest.added_messages {
        return;
    }
    if let Some(tid) = ingest.thread_id
        && slot
            .pool
            .read(move |db| Ok::<_, StoreError>(!db.threads_needing_bodies(&[tid])?.is_empty()))
            .await
            .unwrap_or(false)
    {
        slot.enqueue_fetch(gmail_tid, Format::Full, FetchPriority::SyncNew);
    }
}

async fn run_incremental_poll(
    slot: &Arc<AccountSlot>,
    gmail: &Gmail,
    cursor: Option<HistoryId>,
    pending_alerts: &mut Vec<NewMailAlert>,
    cancel: &CancellationToken,
) -> Result<(), GmailError> {
    let Some(start_id) = cursor else {
        pending_alerts.clear();
        return run_full_resync(slot, gmail, cancel).await;
    };
    let Some(mut changes) = collect_history_changes(slot, gmail, start_id).await? else {
        pending_alerts.clear();
        return run_full_resync(slot, gmail, cancel).await;
    };

    if !changes.deleted_msgs.is_empty() {
        let acct = slot.account;
        let deleted = changes.deleted_msgs;
        slot.write_sync("prune deleted messages from history", move |tx, state| {
            for gmid in &deleted {
                if let Some(msg) = tx.read().message_by_gmail(acct, gmid)? {
                    tx.delete_message(msg.id)?;
                }
            }
            state.emit(Effect::RefreshBadge);
            Ok(())
        })
        .await;
    }

    let mut saw_unknown_label = false;
    let poll_opts = IngestOpts {
        format: Format::Metadata,
        priority: GmailPriority::P2,
        notify_new_mail: true,
        save_attachments: true,
    };
    for gtid in changes.changed_threads {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let res = fetch_and_ingest_thread(slot, gmail, &gtid, poll_opts).await?;
        saw_unknown_label |= res.unknown_labels;
        enqueue_full_if_missing_body(slot, gtid, &res).await;
        pending_alerts.extend(res.alerts);
    }

    if saw_unknown_label {
        super::super::log_err(
            "refresh unknown labels during poll",
            refresh_labels_guarded(slot, gmail, GmailPriority::P2).await,
        );
    }

    let draft_opts = IngestOpts {
        notify_new_mail: false,
        ..poll_opts
    };
    fetch_reconciled_draft_threads(slot, gmail, &mut changes.seen_threads, draft_opts).await?;

    advance_history_and_notify(slot, changes.newest_history, std::mem::take(pending_alerts)).await;
    Ok(())
}

async fn fetch_reconciled_draft_threads(
    slot: &AccountSlot,
    gmail: &Gmail,
    seen_threads: &mut HashSet<GmailThreadId>,
    draft_opts: IngestOpts,
) -> Result<(), GmailError> {
    for gtid in reconcile_drafts_with_gmail(slot, gmail, GmailPriority::P2).await? {
        if seen_threads.insert(gtid.clone()) {
            match fetch_and_ingest_thread(slot, gmail, &gtid, draft_opts).await {
                Ok(res) => enqueue_full_if_missing_body(slot, gtid, &res).await,
                Err(err) => {
                    super::super::log_err("fetch draft thread during poll", Err::<(), _>(err));
                }
            }
        }
    }
    Ok(())
}

async fn advance_history_and_notify(
    slot: &AccountSlot,
    newest: HistoryId,
    alerts: Vec<NewMailAlert>,
) {
    let acct = slot.account;
    let email = (!alerts.is_empty()).then(|| slot.email.clone());
    slot.write_sync("advance history cursor", move |tx, state| {
        tx.set_history(acct, newest)?;
        if let Some(email) = email {
            let mut live_alerts = Vec::with_capacity(alerts.len());
            for item in alerts {
                if tx
                    .read()
                    .thread_row(item.thread_id)?
                    .is_some_and(|row| row.account == acct && row.in_inbox && row.unread)
                {
                    live_alerts.push(item);
                }
            }
            if !live_alerts.is_empty() {
                state.emit(Effect::NotifyNewMail {
                    account: acct,
                    email,
                    items: live_alerts,
                });
            }
        }
        Ok(())
    })
    .await;
}

async fn list_inbox_thread_ids(
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<Vec<GmailThreadId>, GmailError> {
    let inbox_label = SystemLabel::Inbox.label_id();
    list_all_thread_ids(
        gmail,
        ThreadQuery {
            q: None,
            label_id: Some(&inbox_label),
            include_spam_trash: false,
            max_results: Some(500),
            page_token: None,
        },
        priority,
    )
    .await
}

async fn list_starred_and_recent_sent_thread_ids(
    gmail: &Gmail,
    priority: GmailPriority,
) -> Result<(Vec<GmailThreadId>, Vec<GmailThreadId>), GmailError> {
    let starred_label = SystemLabel::Starred.label_id();
    tokio::try_join!(
        list_all_thread_ids(
            gmail,
            ThreadQuery {
                q: None,
                label_id: Some(&starred_label),
                include_spam_trash: false,
                max_results: Some(500),
                page_token: None,
            },
            priority,
        ),
        list_all_thread_ids(
            gmail,
            ThreadQuery {
                q: Some("in:sent newer_than:90d"),
                label_id: None,
                include_spam_trash: false,
                max_results: Some(500),
                page_token: None,
            },
            priority,
        ),
    )
}

async fn list_all_thread_ids(
    gmail: &Gmail,
    base: ThreadQuery<'_>,
    priority: GmailPriority,
) -> Result<Vec<GmailThreadId>, GmailError> {
    paginate(|token| async move {
        let mut q = base;
        q.page_token = token.as_ref();
        let page = gmail.list_threads(q, priority).await?;
        Ok((
            page.threads.into_iter().map(|t| t.id).collect(),
            page.next_page_token,
        ))
    })
    .await
}

async fn list_all_remote_threads(
    gmail: &Gmail,
) -> Result<HashMap<GmailThreadId, Option<HistoryId>>, GmailError> {
    let refs = paginate(|token| async move {
        let page = gmail
            .list_threads(
                ThreadQuery {
                    q: None,
                    label_id: None,
                    include_spam_trash: true,
                    max_results: Some(500),
                    page_token: token.as_ref(),
                },
                GmailPriority::P2,
            )
            .await?;
        Ok((page.threads, page.next_page_token))
    })
    .await?;
    Ok(refs.into_iter().map(|t| (t.id, t.history_id)).collect())
}

#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "full resync compares remote thread map with local states, probes missing threads, and reconciles drafts"
)]
async fn run_full_resync(
    slot: &Arc<AccountSlot>,
    gmail: &Gmail,
    cancel: &CancellationToken,
) -> Result<(), GmailError> {
    slot.set_status(SyncStatus::Syncing).await;
    let new_cursor = gmail.get_profile(GmailPriority::P2).await?.history_id;

    refresh_labels_and_send_as(slot, gmail, GmailPriority::P2).await?;
    let remote_map = list_all_remote_threads(gmail).await?;
    let inbox_ids = list_inbox_thread_ids(gmail, GmailPriority::P2).await?;
    let (starred_ids, sent_ids) =
        list_starred_and_recent_sent_thread_ids(gmail, GmailPriority::P2).await?;
    let mut first_sync_scope: HashSet<GmailThreadId> = inbox_ids
        .into_iter()
        .chain(starred_ids)
        .chain(sent_ids)
        .collect();

    let acct = slot.account;
    let mut local_by_gid: HashMap<GmailThreadId, (ThreadId, Option<HistoryId>)> = slot
        .pool
        .read(move |db| db.thread_sync_states(acct))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.gmail_id, (s.id, s.history_id)))
        .collect();

    let mut to_fetch = Vec::new();
    let mut to_clear_history = Vec::new();
    for (gtid, remote_hid) in remote_map {
        match local_by_gid.remove(&gtid) {
            None if first_sync_scope.contains(&gtid) => to_fetch.push(gtid),
            Some((tid, local_hid)) if local_hid.is_none() || local_hid != remote_hid => {
                to_clear_history.push(tid);
                to_fetch.push(gtid);
            }
            None | Some(_) => {}
        }
    }

    if !to_clear_history.is_empty() {
        let acct = slot.account;
        slot.write_sync("clear changed thread history ids", move |tx, _| {
            tx.clear_thread_history_ids(acct, &to_clear_history)
        })
        .await;
    }

    let mut to_delete = Vec::new();
    for (gid, (tid, _)) in local_by_gid {
        match gmail
            .get_thread(&gid, Format::Minimal, GmailPriority::P2)
            .await
        {
            Ok(_) => to_fetch.push(gid),
            Err(err) if err.outcome == Outcome::NotFound => to_delete.push(tid),
            Err(err) => return Err(err),
        }
    }

    if !to_delete.is_empty() {
        slot.write_sync("delete vanished threads during resync", move |tx, state| {
            for tid in to_delete {
                tx.delete_thread(tid)?;
            }
            state.emit(Effect::RefreshBadge);
            Ok(())
        })
        .await;
    }

    fetch_batch_required(
        slot,
        to_fetch.iter().cloned(),
        FetchPriority::SyncNew,
        cancel,
    )
    .await?;
    if cancel.is_cancelled() {
        return Ok(());
    }

    first_sync_scope.extend(to_fetch);
    let queued_full =
        enqueue_missing_bodies_tracked(slot, first_sync_scope, FetchPriority::SyncNew).await;

    for gtid in reconcile_drafts_with_gmail(slot, gmail, GmailPriority::P2).await? {
        if !queued_full.contains(&gtid) {
            slot.enqueue_fetch(gtid, Format::Full, FetchPriority::SyncNew);
        }
    }

    let acct = slot.account;
    slot.write_sync("store resync history cursor", move |tx, _| {
        tx.set_history(acct, new_cursor)
    })
    .await;
    Ok(())
}

async fn fetch_batch_required(
    slot: &AccountSlot,
    ids: impl IntoIterator<Item = GmailThreadId>,
    priority: FetchPriority,
    cancel: &CancellationToken,
) -> Result<(), GmailError> {
    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let mut total = 0usize;
    for id in ids {
        total = total.saturating_add(1);
        slot.fetch_queue.enqueue(
            FetchReq {
                gmail_id: id,
                format: Format::Metadata,
                priority,
                notify_new_mail: false,
            },
            Some(tx.clone()),
            &slot.activity,
        );
    }
    drop(tx);
    if total == 0 {
        return Ok(());
    }
    let mut settled = 0usize;
    tokio::select! {
        () = cancel.cancelled() => return Ok(()),
        () = async {
            while rx.recv().await.is_some() {
                settled = settled.saturating_add(1);
            }
        } => {}
    }
    if settled >= total {
        Ok(())
    } else {
        Err(GmailError::new(
            Outcome::NoResponse,
            "some conversations could not be read from Gmail",
        ))
    }
}

fn spawn_contacts_backfill(slot: Arc<AccountSlot>, gmail: Arc<Gmail>) {
    let cancel = slot.tasks.token();
    let tasks = slot.tasks.clone();
    tasks.spawn_busy(async move {
        run_contacts_backfill(&slot, &gmail, &cancel).await;
    });
}

async fn run_contacts_backfill(slot: &AccountSlot, gmail: &Gmail, cancel: &CancellationToken) {
    let Some(Ok(ids)) = cancel
        .run_until_cancelled(list_all_thread_ids(
            gmail,
            ThreadQuery {
                q: Some("in:sent newer_than:1y"),
                label_id: None,
                include_spam_trash: false,
                max_results: Some(250),
                page_token: None,
            },
            GmailPriority::P6,
        ))
        .await
    else {
        return;
    };

    let known = known_thread_ids(slot).await;
    let mut sightings = Vec::new();
    for gtid in ids.into_iter().take(CONTACTS_BACKFILL_MAX) {
        if cancel.is_cancelled() || !slot.is_online() {
            break;
        }
        if known.contains(&gtid) {
            continue;
        }
        let Some(fetched) = cancel
            .run_until_cancelled(gmail.get_thread(&gtid, Format::Metadata, GmailPriority::P6))
            .await
        else {
            break;
        };
        let Ok(thread) = fetched else {
            continue;
        };
        sightings.extend(thread.messages.into_iter().filter_map(sighting_from_wire));
    }

    if !sightings.is_empty() && !cancel.is_cancelled() {
        let acct = slot.account;
        slot.write_bg("record contacts backfill sightings", move |tx, _| {
            tx.record_contacts(acct, &sightings)
        })
        .await;
    }
}
