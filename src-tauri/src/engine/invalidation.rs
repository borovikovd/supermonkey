use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use parking_lot::Mutex;

use crate::db::{Changes, Table};
use crate::model::EventSeq;
use crate::model::ipc::DbChanged;

#[derive(Clone)]
pub struct ChangeSink(Arc<dyn Fn(DbChanged) + Send + Sync>);

impl ChangeSink {
    #[must_use]
    pub fn new(f: impl Fn(DbChanged) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub fn send(&self, msg: DbChanged) {
        (self.0)(msg);
    }
}

impl std::fmt::Debug for ChangeSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChangeSink(..)")
    }
}

struct ChangeNotifierInner {
    seq: AtomicI64,
    sink: Mutex<Option<ChangeSink>>,
}

#[derive(Clone)]
pub(crate) struct ChangeNotifier {
    inner: Arc<ChangeNotifierInner>,
}

impl std::fmt::Debug for ChangeNotifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeNotifier")
            .field("seq", &self.latest_seq())
            .finish_non_exhaustive()
    }
}

impl ChangeNotifier {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(ChangeNotifierInner {
                seq: AtomicI64::new(0),
                sink: Mutex::new(None),
            }),
        }
    }

    #[must_use]
    pub(crate) fn latest_seq(&self) -> EventSeq {
        EventSeq(self.inner.seq.load(Ordering::Acquire))
    }

    pub(crate) fn set_sink(&self, sink: Option<ChangeSink>) {
        *self.inner.sink.lock() = sink;
    }

    pub(crate) fn emit(&self, mut change: DbChanged) -> EventSeq {
        if change.is_empty() {
            return self.latest_seq();
        }
        let seq = EventSeq(
            self.inner
                .seq
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1),
        );
        change.seq = seq;
        let sink = self.inner.sink.lock().clone();
        if let Some(sink) = sink {
            sink.send(change);
        }
        seq
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_sink_unlocked(&self) -> bool {
        self.inner.sink.try_lock().is_some()
    }
}

const ACCOUNT_SUMMARY_TABLES: &[Table] = &[
    Table::Accounts,
    Table::Labels,
    Table::Splits,
    Table::Threads,
    Table::Outbox,
    Table::Ops,
    Table::Undo,
    Table::Notices,
    Table::Settings,
];

const LIST_TABLES: &[Table] = &[
    Table::Threads,
    Table::Messages,
    Table::Labels,
    Table::Splits,
    Table::Pins,
    Table::Accounts,
    Table::Drafts,
    Table::Outbox,
    Table::Undo,
];

#[must_use]
pub(crate) fn changes_to_db_changed(changes: Changes, unread_changed: bool) -> DbChanged {
    let app = changes.has_any_account_table(Table::Accounts)
        || changes.has_any_account_table(Table::Settings)
        || unread_changed;
    let mut accounts = Vec::new();
    let mut lists = Vec::new();
    for (acct, tables) in &changes.tables {
        let Some(acct_id) = *acct else {
            continue;
        };
        if ACCOUNT_SUMMARY_TABLES.iter().any(|t| tables.contains(t)) {
            accounts.push(acct_id);
        }
        if LIST_TABLES.iter().any(|t| tables.contains(t)) {
            lists.push(acct_id);
        }
    }
    let all_threads = changes.has_any_account_table(Table::Accounts);
    let all_drafts = changes.has_any_account_table(Table::Accounts);
    DbChanged {
        seq: EventSeq(0),
        app,
        accounts,
        lists,
        threads: changes.threads.into_iter().collect(),
        drafts: changes.drafts.into_iter().collect(),
        all_threads,
        all_drafts,
    }
}
