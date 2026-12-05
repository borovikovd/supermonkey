use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::db::{Changes, Commit, Db, Table};
use crate::model::ipc::DbChanged;
use crate::model::{
    AccountId, DraftId, GmailDraftId, GmailMessageId, HistoryId, LabelId, MessageChange, Millis,
    Rev, ThreadChange, ThreadId,
};

use super::events::{Effect, EffectBus};
use super::runtime::Clock;

const MAX_LANDED_OPS: usize = 128;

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

#[derive(Clone)]
pub(crate) struct ChangeNotifier {
    seq: Arc<AtomicI64>,
    sink: Arc<Mutex<Option<ChangeSink>>>,
}

impl std::fmt::Debug for ChangeNotifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeNotifier")
            .field("rev", &self.latest_rev())
            .finish_non_exhaustive()
    }
}

impl ChangeNotifier {
    #[must_use]
    pub(crate) fn new(initial_rev: Rev) -> Self {
        Self {
            seq: Arc::new(AtomicI64::new(initial_rev.0)),
            sink: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub(crate) fn latest_rev(&self) -> Rev {
        Rev(self.seq.load(Ordering::Acquire))
    }

    pub(crate) fn set_sink(&self, sink: Option<ChangeSink>) {
        *self.sink.lock() = sink;
    }

    pub(crate) fn emit(&self, mut change: DbChanged) -> Rev {
        if change.is_empty() {
            return self.latest_rev();
        }
        let rev = Rev(self.seq.fetch_add(1, Ordering::AcqRel).saturating_add(1));
        change.rev = rev;
        let sink = self.sink.lock().clone();
        if let Some(sink) = sink {
            sink.send(change);
        }
        rev
    }
}

const FLAG_OPEN: u8 = 1;
const FLAG_PREFETCH: u8 = 2;

#[derive(Debug, Default)]
pub(crate) struct Presence {
    open_drafts: HashSet<DraftId>,
    threads: HashMap<ThreadId, u8>,
}

impl Presence {
    pub(crate) fn open_draft(&mut self, draft: DraftId) {
        self.open_drafts.insert(draft);
    }

    pub(crate) fn close_draft(&mut self, draft: &DraftId) {
        self.open_drafts.remove(draft);
    }

    #[must_use]
    pub(crate) fn is_draft_open(&self, draft: &DraftId) -> bool {
        self.open_drafts.contains(draft)
    }

    pub(crate) fn watch_thread(&mut self, thread: ThreadId, open: bool) {
        let bit = if open { FLAG_OPEN } else { FLAG_PREFETCH };
        *self.threads.entry(thread).or_insert(0) |= bit;
    }

    pub(crate) fn unwatch_thread(&mut self, thread: ThreadId, open: bool) {
        let bit = if open { FLAG_OPEN } else { FLAG_PREFETCH };
        if let Some(flags) = self.threads.get_mut(&thread) {
            *flags &= !bit;
            if *flags == 0 {
                self.threads.remove(&thread);
            }
        }
    }

    #[must_use]
    pub(crate) fn open_threads(&self) -> HashSet<ThreadId> {
        self.threads
            .iter()
            .filter_map(|(&tid, &flags)| (flags & FLAG_OPEN != 0).then_some(tid))
            .collect()
    }

    #[must_use]
    pub(crate) fn watched_threads(&self) -> Vec<ThreadId> {
        self.threads.keys().copied().collect()
    }

    pub(crate) fn reset(&mut self) {
        self.open_drafts.clear();
        self.threads.clear();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModifyOpPayload {
    pub(crate) thread: ThreadId,
    pub(crate) gmail_msg_ids: Vec<GmailMessageId>,
    pub(crate) add: Vec<LabelId>,
    pub(crate) remove: Vec<LabelId>,
    pub(crate) revert: ThreadChange,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct ThreadChangeRef<'a> {
    pub(crate) thread: ThreadId,
    pub(crate) messages: &'a [MessageChange],
    pub(crate) snooze_before: Option<Millis>,
    pub(crate) snooze_after: Option<Millis>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModifyOpPayloadRef<'a> {
    pub(crate) thread: ThreadId,
    pub(crate) gmail_msg_ids: &'a [&'a GmailMessageId],
    pub(crate) add: &'a [LabelId],
    pub(crate) remove: &'a [LabelId],
    pub(crate) revert: ThreadChangeRef<'a>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateLabelOpPayload {
    pub(crate) local_id: LabelId,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateLabelOpPayloadRef<'a> {
    pub(crate) local_id: &'a LabelId,
    pub(crate) name: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftOpPayload {
    pub(crate) draft_id: DraftId,
    pub(crate) gmail_draft_id: Option<GmailDraftId>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftOpPayloadRef<'a> {
    pub(crate) draft_id: &'a DraftId,
    pub(crate) gmail_draft_id: Option<&'a GmailDraftId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrashSentOpPayload {
    pub(crate) gmail_msg_id: GmailMessageId,
}

#[derive(Debug, Clone)]
pub(crate) struct LandedOp {
    pub(crate) gmail_msg_ids: Vec<GmailMessageId>,
    pub(crate) add: Vec<LabelId>,
    pub(crate) remove: Vec<LabelId>,
    pub(crate) at_rev: Rev,
    pub(crate) min_history_id: Option<HistoryId>,
}

#[derive(Debug, Default)]
pub(crate) struct Freshness {
    labels_gen: HashMap<AccountId, u64>,
    send_as_gen: HashMap<AccountId, u64>,
    landed: HashMap<AccountId, VecDeque<LandedOp>>,
}

impl Freshness {
    #[must_use]
    pub(crate) fn labels_gen(&self, account: AccountId) -> u64 {
        self.labels_gen.get(&account).copied().unwrap_or(0)
    }

    pub(crate) fn bump_labels(&mut self, account: AccountId) -> u64 {
        let slot = self.labels_gen.entry(account).or_insert(0);
        *slot = slot.saturating_add(1);
        *slot
    }

    #[must_use]
    pub(crate) fn send_as_gen(&self, account: AccountId) -> u64 {
        self.send_as_gen.get(&account).copied().unwrap_or(0)
    }

    pub(crate) fn bump_send_as(&mut self, account: AccountId) -> u64 {
        let slot = self.send_as_gen.entry(account).or_insert(0);
        *slot = slot.saturating_add(1);
        *slot
    }

    pub(crate) fn record_landed(&mut self, account: AccountId, op: LandedOp) {
        let list = self.landed.entry(account).or_default();
        list.push_back(op);
        while list.len() > MAX_LANDED_OPS {
            list.pop_front();
        }
    }

    pub(crate) fn landed_since(
        &self,
        account: AccountId,
        since_rev: Rev,
    ) -> impl Iterator<Item = &LandedOp> {
        self.landed
            .get(&account)
            .into_iter()
            .flat_map(VecDeque::iter)
            .filter(move |op| op.at_rev > since_rev)
    }

    pub(crate) fn clear_account(&mut self, account: AccountId) {
        self.labels_gen.remove(&account);
        self.send_as_gen.remove(&account);
        self.landed.remove(&account);
    }
}

pub struct WriterState {
    pub(crate) freshness: Freshness,
    pub(crate) clock: Clock,
    pub(crate) bus: EffectBus,
    presence: Arc<Mutex<Presence>>,
    notifier: ChangeNotifier,
    staged_effects: Vec<Effect>,
    staged_drop_drafts: Vec<DraftId>,
}

impl std::fmt::Debug for WriterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterState").finish_non_exhaustive()
    }
}

impl WriterState {
    #[must_use]
    pub(crate) fn new(
        clock: Clock,
        bus: EffectBus,
        presence: Arc<Mutex<Presence>>,
        notifier: ChangeNotifier,
    ) -> Self {
        Self {
            freshness: Freshness::default(),
            clock,
            bus,
            presence,
            notifier,
            staged_effects: Vec::new(),
            staged_drop_drafts: Vec::new(),
        }
    }

    pub(crate) fn emit(&mut self, effect: Effect) {
        self.staged_effects.push(effect);
    }

    pub(crate) fn drop_open_draft(&mut self, draft: DraftId) {
        self.staged_drop_drafts.push(draft);
    }

    #[must_use]
    pub(crate) fn is_draft_open(&self, draft: &DraftId) -> bool {
        self.presence.lock().is_draft_open(draft)
    }

    pub(crate) fn on_commit(&mut self, _db: Db<'_>, commit: &Commit) {
        let drops = std::mem::take(&mut self.staged_drop_drafts);
        if !drops.is_empty() {
            let mut p = self.presence.lock();
            for d in &drops {
                p.close_draft(d);
            }
        }
        let effects = std::mem::take(&mut self.staged_effects);
        self.bus.emit_all(effects);
        let dirty = changes_to_db_changed(&commit.changes);
        let _rev = self.notifier.emit(dirty);
    }

    pub(crate) fn on_rollback(&mut self) {
        self.staged_effects.clear();
        self.staged_drop_drafts.clear();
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
];

fn changes_to_db_changed(changes: &Changes) -> DbChanged {
    let app = changes.has_any_account_table(Table::Accounts)
        || changes.has_any_account_table(Table::Settings)
        || changes.has_any_account_table(Table::Threads);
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
    let all_threads = changes.has_any_account_table(Table::Accounts)
        || changes.has_any_account_table(Table::Attachments);
    let all_drafts = changes.has_any_account_table(Table::Accounts);
    DbChanged {
        rev: Rev(0),
        app,
        accounts,
        lists,
        threads: changes.threads.iter().copied().collect(),
        drafts: changes.drafts.iter().cloned().collect(),
        all_threads,
        all_drafts,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::db::{Priority as StorePriority, StoreError, Writer};
    use crate::engine::runtime::Activity;

    #[test]
    fn failed_commit_drops_effects_and_change_sink_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("writer.db");
        let (bus, mut effects_rx) = EffectBus::new(Activity::new());
        let presence = Arc::new(Mutex::new(Presence::default()));
        let notifier = ChangeNotifier::new(Rev(0));
        let notifier_c = notifier.clone();
        let changes: Arc<Mutex<Vec<DbChanged>>> = Arc::new(Mutex::new(Vec::new()));
        let changes_c = Arc::clone(&changes);
        let reentrant_ok = Arc::new(AtomicBool::new(false));
        let reentrant_c = Arc::clone(&reentrant_ok);
        notifier.set_sink(Some(ChangeSink::new(move |msg| {
            let unlocked = notifier_c.sink.try_lock().is_some();
            reentrant_c.store(unlocked, Ordering::SeqCst);
            changes_c.lock().push(msg);
        })));
        let state = WriterState::new(Clock::manual(Millis(1_000)), bus, presence, notifier);
        let writer = Writer::start(
            &db_path,
            state,
            WriterState::on_commit,
            WriterState::on_rollback,
        )
        .unwrap();

        let err = writer
            .call(StorePriority::Ui, |tx, st| {
                let _acct = tx.create_account("ghost@acme.test", "Ghost")?;
                st.emit(Effect::RefreshBadge);
                tx.fail_commit();
                Ok::<_, StoreError>(())
            })
            .wait();
        assert!(err.is_err(), "fail_commit aborts transaction");
        assert!(
            effects_rx.try_recv().is_err(),
            "rollback drops staged effects"
        );
        assert!(changes.lock().is_empty(), "rollback emits no DbChanged");

        writer
            .call(StorePriority::Ui, |tx, _st| {
                let _acct = tx.create_account("ana@acme.test", "Ana")?;
                Ok::<_, StoreError>(())
            })
            .wait()
            .unwrap();
        let emitted = changes.lock().clone();
        assert_eq!(emitted.len(), 1, "commit emits one DbChanged");
        assert!(emitted[0].app, "account creation invalidates app");
        assert!(
            reentrant_ok.load(Ordering::SeqCst),
            "sink lock must be released before invoking ChangeSink callback"
        );
        writer.stop().wait().unwrap();
    }
}
