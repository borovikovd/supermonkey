use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::db::{Changes, Commit, Db, Table};
use crate::model::ipc::DbChanged;
use crate::model::{
    AccountId, DraftId, EventSeq, GmailDraftId, GmailMessageId, HistoryId, LabelId, MessageChange,
    Millis, Rev, ThreadChange, ThreadId,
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
    inbox_unread: HashMap<AccountId, u32>,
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
            inbox_unread: HashMap::new(),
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

    pub(crate) fn on_commit(&mut self, db: Db<'_>, mut commit: Commit) {
        let drops = std::mem::take(&mut self.staged_drop_drafts);
        if !drops.is_empty() {
            let mut p = self.presence.lock();
            for d in &drops {
                p.close_draft(d);
            }
        }
        let mut effects = std::mem::take(&mut self.staged_effects);
        if !commit.changes.removed_attachment_files.is_empty() {
            let live = db.all_live_attachment_paths().unwrap_or_default();
            let dead: Vec<String> = std::mem::take(&mut commit.changes.removed_attachment_files)
                .into_iter()
                .filter(|p| !live.contains(p.as_str()))
                .collect();
            if !dead.is_empty() {
                effects.push(Effect::RemoveAttachmentFiles(dead));
            }
        }
        self.bus.emit_all(effects);
        let unread_changed = self.check_unread_changed(db, &commit.changes);
        let dirty = changes_to_db_changed(commit.changes, unread_changed);
        let _rev = self.notifier.emit(dirty);
    }

    fn check_unread_changed(&mut self, db: Db<'_>, changes: &Changes) -> bool {
        let mut unread_dirty = false;
        for (acct, tables) in &changes.tables {
            let Some(acct_id) = *acct else {
                continue;
            };
            if tables.contains(&Table::Accounts) && db.account(acct_id).ok().flatten().is_none() {
                self.inbox_unread.remove(&acct_id);
                continue;
            }
            if tables.contains(&Table::Threads)
                && let Ok(count) = db.inbox_unread(acct_id)
                && self.inbox_unread.insert(acct_id, count) != Some(count)
            {
                unread_dirty = true;
            }
        }
        unread_dirty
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
    Table::Undo,
];

fn changes_to_db_changed(changes: Changes, unread_changed: bool) -> DbChanged {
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
        let notifier = ChangeNotifier::new();
        let notifier_c = notifier.clone();
        let changes: Arc<Mutex<Vec<DbChanged>>> = Arc::new(Mutex::new(Vec::new()));
        let changes_c = Arc::clone(&changes);
        let reentrant_ok = Arc::new(AtomicBool::new(false));
        let reentrant_c = Arc::clone(&reentrant_ok);
        notifier.set_sink(Some(ChangeSink::new(move |msg| {
            let unlocked = notifier_c.inner.sink.try_lock().is_some();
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

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies targeted DbChanged invalidation, unread gating, and draft-safe attachment cleanup"
    )]
    fn body_store_targets_thread_without_all_threads_and_delete_cleans_unreferenced_attachments() {
        use crate::db::{
            DraftAttachmentItem, DraftRecord, MessageBodyWrite, NewAttachment, NewMessage,
        };
        use crate::model::{
            Addr, DraftKind, DraftLifecycle, GmailMessageId, GmailThreadId, LabelSet, SystemLabel,
        };

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("chatter.db");
        let (bus, mut effects_rx) = EffectBus::new(Activity::new());
        let presence = Arc::new(Mutex::new(Presence::default()));
        let notifier = ChangeNotifier::new();
        let changes: Arc<Mutex<Vec<DbChanged>>> = Arc::new(Mutex::new(Vec::new()));
        let changes_c = Arc::clone(&changes);
        notifier.set_sink(Some(ChangeSink::new(move |msg| {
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

        let (acct, tid1, mid1) = writer
            .call(StorePriority::Ui, |tx, _st| {
                let acct = tx.create_account("ana@acme.test", "Ana")?;
                let tid = tx.place_thread(acct.id, &GmailThreadId("gt-1".to_owned()), None)?;
                let mut labels = LabelSet::new();
                labels.insert(SystemLabel::Inbox.label_id());
                labels.insert(SystemLabel::Unread.label_id());
                let mid = tx.upsert_message(
                    acct.id,
                    tid,
                    &NewMessage {
                        gmail_id: GmailMessageId("gm-1".to_owned()),
                        date: Millis(1_000),
                        from: Addr::new("bob@acme.test"),
                        to: vec![Addr::new("ana@acme.test")],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        reply_to: Vec::new(),
                        subject: "Doc".to_owned(),
                        snippet: "Attached".to_owned(),
                        message_id_hdr: None,
                        in_reply_to: None,
                        references: Vec::new(),
                        is_list: false,
                        is_draft: false,
                        sm_draft_id: None,
                        labels,
                        has_attachments: Some(true),
                    },
                )?;
                tx.derive_thread(tid)?;
                Ok::<_, StoreError>((acct.id, tid, mid))
            })
            .wait()
            .unwrap();
        changes.lock().clear();

        let att_path_1 = dir.path().join("attachments/1-doc.pdf");
        let att_str_1 = att_path_1.to_string_lossy().into_owned();
        let att_str_1_c = att_str_1.clone();
        writer
            .call(StorePriority::Sync, move |tx, _st| {
                tx.store_message_body(
                    mid1,
                    &MessageBodyWrite {
                        html: "<p>Body</p>",
                        quote_html: None,
                        body_text: "Body",
                        attachments: &[NewAttachment {
                            part_id: "1".to_owned(),
                            filename: "doc.pdf".to_owned(),
                            mime_type: "application/pdf".to_owned(),
                            size: 10,
                            gmail_att_id: None,
                            content_id: None,
                            is_inline: false,
                            local_path: Some(att_str_1_c),
                        }],
                    },
                )
            })
            .wait()
            .unwrap();

        let body_events = std::mem::take(&mut *changes.lock());
        assert_eq!(body_events.len(), 1, "body store emits one DbChanged");
        assert!(
            !body_events[0].all_threads,
            "body store must not invalidate all_threads"
        );
        assert_eq!(
            body_events[0].threads,
            vec![tid1],
            "body store targets only the updated thread"
        );
        assert!(
            !body_events[0].app,
            "body store with unchanged unread count skips AppState refresh"
        );

        writer
            .call(StorePriority::Sync, move |tx, _st| tx.delete_thread(tid1))
            .wait()
            .unwrap();
        let delete_events = std::mem::take(&mut *changes.lock());
        assert_eq!(delete_events.len(), 1, "thread delete emits one DbChanged");
        assert!(
            delete_events[0].app,
            "deleting unread inbox thread invalidates AppState"
        );
        let mut emitted_effects = Vec::new();
        while let Ok((eff, _busy)) = effects_rx.try_recv() {
            emitted_effects.push(eff);
        }
        assert_eq!(
            emitted_effects,
            vec![Effect::RemoveAttachmentFiles(vec![att_str_1])],
            "unreferenced attachment file is scheduled for removal"
        );

        let att_path_2 = dir.path().join("attachments/2-shared.pdf");
        let att_str_2 = att_path_2.to_string_lossy().into_owned();
        let tid2 = writer
            .call(StorePriority::Sync, move |tx, _st| {
                let tid = tx.place_thread(acct, &GmailThreadId("gt-2".to_owned()), None)?;
                let mid = tx.upsert_message(
                    acct,
                    tid,
                    &NewMessage {
                        gmail_id: GmailMessageId("gm-2".to_owned()),
                        date: Millis(2_000),
                        from: Addr::new("bob@acme.test"),
                        to: vec![Addr::new("ana@acme.test")],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        reply_to: Vec::new(),
                        subject: "Shared".to_owned(),
                        snippet: "Shared".to_owned(),
                        message_id_hdr: None,
                        in_reply_to: None,
                        references: Vec::new(),
                        is_list: false,
                        is_draft: false,
                        sm_draft_id: None,
                        labels: LabelSet::new(),
                        has_attachments: Some(true),
                    },
                )?;
                tx.store_message_body(
                    mid,
                    &MessageBodyWrite {
                        html: "<p>Shared</p>",
                        quote_html: None,
                        body_text: "Shared",
                        attachments: &[NewAttachment {
                            part_id: "1".to_owned(),
                            filename: "shared.pdf".to_owned(),
                            mime_type: "application/pdf".to_owned(),
                            size: 10,
                            gmail_att_id: None,
                            content_id: None,
                            is_inline: false,
                            local_path: Some(att_str_2.clone()),
                        }],
                    },
                )?;
                tx.put_draft(&DraftRecord {
                    id: DraftId("fwd-1".to_owned()),
                    account: acct,
                    kind: DraftKind::Forward,
                    reply_all: false,
                    thread: Some(tid),
                    target: Some(mid),
                    started_on_latest: true,
                    from: None,
                    to: Vec::new(),
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: "Fwd: Shared".to_owned(),
                    body_html: String::new(),
                    snippet: String::new(),
                    quote_html: None,
                    attachments: vec![DraftAttachmentItem {
                        id: "da-1".to_owned(),
                        filename: "shared.pdf".to_owned(),
                        mime_type: "application/pdf".to_owned(),
                        size: 10,
                        path: Some(att_str_2),
                        source: None,
                        gmail_att_id: None,
                    }],
                    in_reply_to: None,
                    references: Vec::new(),
                    updated_at: Millis(2_000),
                    lifecycle: DraftLifecycle::kept(),
                    rev: Rev(0),
                    in_outbox: false,
                })?;
                Ok::<_, StoreError>(tid)
            })
            .wait()
            .unwrap();
        while effects_rx.try_recv().is_ok() {}

        writer
            .call(StorePriority::Sync, move |tx, _st| tx.delete_thread(tid2))
            .wait()
            .unwrap();
        let mut after_shared_delete = Vec::new();
        while let Ok((eff, _busy)) = effects_rx.try_recv() {
            after_shared_delete.push(eff);
        }
        assert!(
            after_shared_delete.is_empty(),
            "attachment still referenced by a live draft must not be deleted"
        );
        writer.stop().wait().unwrap();
    }
}
