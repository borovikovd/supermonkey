use std::collections::{BTreeMap, HashMap};

use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::gmail::{Format, Priority as GmailPriority};
use crate::model::GmailThreadId;

use super::super::runtime::{Activity, Busy};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum FetchPriority {
    OpenConversation,
    SentThread,
    SyncNew,
    ConnectInbox,
    ConnectSecondary,
}

impl FetchPriority {
    #[must_use]
    pub(crate) const fn gmail(self) -> GmailPriority {
        match self {
            Self::OpenConversation | Self::SentThread => GmailPriority::P1,
            Self::SyncNew => GmailPriority::P2,
            Self::ConnectInbox => GmailPriority::P4,
            Self::ConnectSecondary => GmailPriority::P5,
        }
    }
}

#[derive(Debug)]
pub(crate) struct FetchReq {
    pub(crate) gmail_id: GmailThreadId,
    pub(crate) format: Format,
    pub(crate) priority: FetchPriority,
    pub(crate) notify_new_mail: bool,
}

#[derive(Debug)]
pub(crate) struct FetchJob {
    pub(crate) gmail_id: GmailThreadId,
    pub(crate) format: Format,
    pub(crate) priority: FetchPriority,
    pub(crate) notify_new_mail: bool,
    barriers: Vec<mpsc::UnboundedSender<()>>,
    _busy: Busy,
}

struct QueuedEntry {
    seq: u64,
    priority: FetchPriority,
    format: Format,
    notify_new_mail: bool,
    barriers: Vec<mpsc::UnboundedSender<()>>,
    busy: Busy,
}

struct InFlightEntry {
    format: Format,
    requeue: Option<QueuedEntry>,
    barriers: Vec<mpsc::UnboundedSender<()>>,
}

struct QueueInner {
    next_seq: u64,
    by_id: HashMap<GmailThreadId, QueuedEntry>,
    order: BTreeMap<(FetchPriority, u64), GmailThreadId>,
    in_flight: HashMap<GmailThreadId, InFlightEntry>,
}

pub(crate) struct FetchQueue {
    inner: Mutex<QueueInner>,
    notify: Notify,
}

impl std::fmt::Debug for FetchQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.inner.lock();
        f.debug_struct("FetchQueue")
            .field("queued", &g.by_id.len())
            .field("in_flight", &g.in_flight.len())
            .finish_non_exhaustive()
    }
}

impl Default for FetchQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl FetchQueue {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                next_seq: 0,
                by_id: HashMap::new(),
                order: BTreeMap::new(),
                in_flight: HashMap::new(),
            }),
            notify: Notify::new(),
        }
    }

    pub(crate) fn enqueue(
        &self,
        req: FetchReq,
        barrier: Option<mpsc::UnboundedSender<()>>,
        activity: &Activity,
    ) {
        let mut g = self.inner.lock();
        if enqueue_in_flight(&mut g, &req, barrier.as_ref(), activity) {
            return;
        }
        if let Some(existing) = g.by_id.get_mut(&req.gmail_id) {
            let old_key = (existing.priority, existing.seq);
            let new_prio = existing.priority.min(req.priority);
            existing.format = merge_format(existing.format, req.format);
            existing.notify_new_mail |= req.notify_new_mail;
            if let Some(b) = barrier {
                existing.barriers.push(b);
            }
            if new_prio != existing.priority {
                existing.priority = new_prio;
                let new_key = (new_prio, existing.seq);
                g.order.remove(&old_key);
                g.order.insert(new_key, req.gmail_id);
            }
            return;
        }
        g.next_seq = g.next_seq.saturating_add(1);
        let seq = g.next_seq;
        g.by_id.insert(
            req.gmail_id.clone(),
            QueuedEntry {
                seq,
                priority: req.priority,
                format: req.format,
                notify_new_mail: req.notify_new_mail,
                barriers: barrier.into_iter().collect(),
                busy: activity.enter(),
            },
        );
        g.order.insert((req.priority, seq), req.gmail_id);
        drop(g);
        self.notify.notify_one();
    }

    pub(crate) async fn pop(&self, cancel: &CancellationToken) -> Option<FetchJob> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(job) = self.try_pop() {
                return Some(job);
            }
            if cancel.is_cancelled() {
                return None;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = notified => {}
            }
        }
    }

    fn try_pop(&self) -> Option<FetchJob> {
        let mut g = self.inner.lock();
        let (_, gmail_id) = g.order.pop_first()?;
        let (in_flight_id, entry) = g.by_id.remove_entry(&gmail_id)?;
        g.in_flight.insert(
            in_flight_id,
            InFlightEntry {
                format: entry.format,
                requeue: None,
                barriers: Vec::new(),
            },
        );
        Some(FetchJob {
            gmail_id,
            format: entry.format,
            priority: entry.priority,
            notify_new_mail: entry.notify_new_mail,
            barriers: entry.barriers,
            _busy: entry.busy,
        })
    }

    pub(crate) fn finish(&self, job: FetchJob, settled: bool) {
        let mut g = self.inner.lock();
        let flight = g.in_flight.remove_entry(&job.gmail_id);
        let (requeue, late_barriers) = match flight {
            Some((flight_id, f)) => (f.requeue.map(|e| (flight_id, e)), f.barriers),
            None => (None, Vec::new()),
        };
        let requeued = requeue.is_some();
        if let Some((flight_id, entry)) = requeue {
            let key = (entry.priority, entry.seq);
            g.by_id.insert(flight_id, entry);
            g.order.insert(key, job.gmail_id);
        }
        drop(g);
        if requeued {
            self.notify.notify_one();
        }
        if settled {
            for barrier in job.barriers.iter().chain(&late_barriers) {
                let _sent = barrier.send(());
            }
        }
    }

    pub(crate) fn clear(&self) {
        let mut g = self.inner.lock();
        g.by_id.clear();
        g.order.clear();
        for flight in g.in_flight.values_mut() {
            flight.requeue = None;
        }
    }
}

fn enqueue_in_flight(
    g: &mut QueueInner,
    req: &FetchReq,
    barrier: Option<&mpsc::UnboundedSender<()>>,
    activity: &Activity,
) -> bool {
    let Some(flight_fmt) = g.in_flight.get(&req.gmail_id).map(|f| f.format) else {
        return false;
    };
    // Only requeue an in-flight fetch when upgrading Metadata/Minimal to Full,
    // carrying a new-mail alert, or triggered by a remote mutation (SyncNew /
    // SentThread). OpenConversation only requests missing bodies, so an already
    // in-flight Full fetch satisfies it without a duplicate request.
    let needs_requeue = matches!(
        (flight_fmt, req.format),
        (Format::Metadata | Format::Minimal, Format::Full)
    ) || req.notify_new_mail
        || matches!(
            req.priority,
            FetchPriority::SentThread | FetchPriority::SyncNew
        );
    if needs_requeue {
        let next_seq = g.next_seq.saturating_add(1);
        let mut used_seq = false;
        if let Some(flight) = g.in_flight.get_mut(&req.gmail_id) {
            if let Some(rq) = &mut flight.requeue {
                rq.priority = rq.priority.min(req.priority);
                rq.format = merge_format(rq.format, req.format);
                rq.notify_new_mail |= req.notify_new_mail;
                if let Some(b) = barrier {
                    rq.barriers.push(b.clone());
                }
            } else {
                used_seq = true;
                flight.requeue = Some(QueuedEntry {
                    seq: next_seq,
                    priority: req.priority,
                    format: req.format,
                    notify_new_mail: req.notify_new_mail,
                    barriers: barrier.cloned().into_iter().collect(),
                    busy: activity.enter(),
                });
            }
        }
        if used_seq {
            g.next_seq = next_seq;
        }
    } else if let Some(flight) = g.in_flight.get_mut(&req.gmail_id) {
        if let Some(rq) = &mut flight.requeue {
            rq.priority = rq.priority.min(req.priority);
            rq.format = merge_format(rq.format, req.format);
            if let Some(b) = barrier {
                rq.barriers.push(b.clone());
            }
        } else if let Some(b) = barrier {
            flight.barriers.push(b.clone());
        }
    }
    true
}

const fn merge_format(a: Format, b: Format) -> Format {
    match (a, b) {
        (Format::Full, _) | (_, Format::Full) => Format::Full,
        (Format::Metadata, _) | (_, Format::Metadata) => Format::Metadata,
        (Format::Minimal, Format::Minimal) => Format::Minimal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str, format: Format, priority: FetchPriority) -> FetchReq {
        FetchReq {
            gmail_id: GmailThreadId(id.to_owned()),
            format,
            priority,
            notify_new_mail: false,
        }
    }

    #[test]
    fn open_conversation_coalesces_with_in_flight_full_fetch_but_upgrades_metadata() {
        let q = FetchQueue::new();
        let activity = Activity::new();

        q.enqueue(
            req("t1", Format::Full, FetchPriority::OpenConversation),
            None,
            &activity,
        );
        let job = q.try_pop().expect("first full fetch");
        q.enqueue(
            req("t1", Format::Full, FetchPriority::OpenConversation),
            None,
            &activity,
        );
        q.finish(job, true);
        assert!(
            q.try_pop().is_none(),
            "duplicate OpenConversation must not requeue an already in-flight Full fetch"
        );

        q.enqueue(
            req("t2", Format::Metadata, FetchPriority::ConnectInbox),
            None,
            &activity,
        );
        let meta = q.try_pop().expect("metadata fetch");
        q.enqueue(
            req("t2", Format::Full, FetchPriority::OpenConversation),
            None,
            &activity,
        );
        q.finish(meta, true);
        let upgraded = q
            .try_pop()
            .expect("OpenConversation must upgrade in-flight Metadata to Full");
        assert_eq!(upgraded.format, Format::Full);
        assert_eq!(upgraded.priority, FetchPriority::OpenConversation);
        q.finish(upgraded, true);
    }

    #[test]
    fn sync_new_and_sent_thread_still_requeue_in_flight_full_fetch() {
        let q = FetchQueue::new();
        let activity = Activity::new();

        for prio in [FetchPriority::SyncNew, FetchPriority::SentThread] {
            q.enqueue(
                req("t1", Format::Full, FetchPriority::OpenConversation),
                None,
                &activity,
            );
            let job = q.try_pop().expect("in-flight full fetch");
            q.enqueue(req("t1", Format::Full, prio), None, &activity);
            if prio == FetchPriority::SyncNew {
                // OpenConversation promotes an existing requeue to P1 without duplicating.
                q.enqueue(
                    req("t1", Format::Full, FetchPriority::OpenConversation),
                    None,
                    &activity,
                );
            }
            q.finish(job, true);
            let follow_up = q.try_pop().expect("mutation priority must requeue");
            assert_eq!(
                follow_up.priority,
                if prio == FetchPriority::SyncNew {
                    FetchPriority::OpenConversation
                } else {
                    prio
                }
            );
            q.finish(follow_up, true);
            assert!(q.try_pop().is_none());
        }
    }
}
