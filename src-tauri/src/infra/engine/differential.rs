use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::app::contract::{
    Action, ChannelMessage, DraftAttachment, DraftFields, DraftSave, ModifyAction, NumberedAction,
    Setting, SnoozeChange, SplitInfo, SubKey, Submitted,
};
use crate::app::model::{
    AccountId, ActionNo, Addr, DraftDefaults, DraftId, DraftKind, DraftLifecycle, DraftWait,
    GmailDraftId, GmailMessageId, GmailThreadId, HistoryId, LabelId, LabelSet, Millis, ModifyKind,
    NoticeId, NoticeKind, OutboxId, OutboxItem, OutboxState, PinKind, Rev, SplitId, SplitKind,
    SubId, ThreadId, UndoAction, UndoEntryId, View,
};
use crate::app::usecases::outbox::OutboxNotice;
use crate::infra::store::{
    MessageBodyWrite, NewAttachment, NewDraft, NewMessage, NewNotice, NewOutbox,
    Priority as StorePriority, StoreError, WriteTx, Writer, with_write_tx,
};

use super::events::{Effect, EffectBus};
use super::runtime::{Activity, Busy, Clock};
use super::writer_state::{ChannelSink, WriterState};
use super::{actions, actions_old, interpreter};

const NOW: Millis = Millis(1_800_000_000_000);
const STEPS: usize = 1_600;
const REMOVE_BEN_AT: usize = 1_100;
const REMOVE_ANA_AT: usize = 1_500;
const EFFECTS_EXPECTED: [&str; 11] = [
    "KickOps",
    "KickSnooze",
    "RefreshBadge",
    "OpenConversation",
    "SubscribeList",
    "MoreResults",
    "Unsubscribe",
    "ResetSubs",
    "RemoveAccount",
    "RemoveAttachmentFiles",
    "RemoveDraftFiles",
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap()).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

struct Seeded {
    ana: AccountId,
    ben: AccountId,
    threads: Vec<ThreadId>,
    labels: Vec<LabelId>,
    splits: Vec<SplitId>,
    split_infos: Vec<SplitInfo>,
    drafts: Vec<DraftId>,
    outbox: Vec<OutboxId>,
    notices: Vec<NoticeId>,
    undo: Vec<(AccountId, UndoEntryId)>,
}

fn message(account_tag: &str, thread: usize, idx: usize, labels: &[&str]) -> NewMessage {
    let mine = labels.contains(&"SENT") || labels.contains(&"DRAFT");
    let from = if mine {
        Addr::named("Ana Ames", "ana@acme.test")
    } else {
        Addr::named("Kim Kite", "kim@kite.test")
    };
    NewMessage {
        gmail_id: GmailMessageId(format!("{account_tag}-m-{thread}-{idx}")),
        date: Millis(1_700_000_000_000 + i64::try_from(thread * 10 + idx).unwrap() * 60_000),
        from,
        to: vec![Addr::named("Ana Ames", "ana@acme.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: format!("Topic {thread}"),
        snippet: format!("Snippet {thread}-{idx}"),
        message_id_hdr: Some(format!("<{account_tag}-{thread}-{idx}@kite.test>")),
        in_reply_to: None,
        references: Vec::new(),
        is_list: thread.is_multiple_of(5),
        is_draft: labels.contains(&"DRAFT"),
        sm_draft_id: None,
        labels: labels
            .iter()
            .map(|l| LabelId((*l).to_owned()))
            .collect::<LabelSet>(),
        has_attachments: Some(false),
    }
}

const SHAPES: [&[&[&str]]; 8] = [
    &[&["INBOX", "UNREAD"]],
    &[&["INBOX"], &["SENT"], &["INBOX", "UNREAD", "STARRED"]],
    &[&["INBOX", "L_work"], &["TRASH"]],
    &[&["SPAM"]],
    &[&[], &["SENT"]],
    &[&["INBOX"], &["DRAFT"]],
    &[&["TRASH"], &["TRASH"]],
    &[&["STARRED", "L_home"], &["INBOX", "UNREAD"]],
];

fn seed_mail(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    tag: &str,
    count: usize,
) -> Result<Vec<ThreadId>, StoreError> {
    let mut threads = Vec::new();
    for t in 0..count {
        let tid = tx.place_thread(
            account,
            &GmailThreadId(format!("{tag}-t-{t}")),
            Some(HistoryId(1000)),
        )?;
        for (idx, labels) in SHAPES[t % SHAPES.len()].iter().enumerate() {
            let id = tx.upsert_message(account, tid, &message(tag, t, idx, labels))?;
            if t % 3 != 2 {
                let stored = [NewAttachment {
                    part_id: "1".to_owned(),
                    filename: "kept.pdf".to_owned(),
                    mime_type: "application/pdf".to_owned(),
                    size: 9,
                    gmail_att_id: None,
                    content_id: None,
                    is_inline: false,
                    local_path: Some(format!("/attachments/{tag}-{t}.pdf")),
                }];
                tx.store_message_body(
                    id,
                    &MessageBodyWrite {
                        html: "<p>Body</p>",
                        quote_html: None,
                        body_text: "Body",
                        attachments: if tag == "ben" && idx == 0 {
                            &stored
                        } else {
                            &[]
                        },
                    },
                )?;
            }
        }
        tx.derive_thread(tid)?;
        match t % 6 {
            1 => tx.set_thread_snooze(tid, Some(Millis(NOW.0 - 5_000)))?,
            4 => tx.set_thread_snooze(tid, Some(Millis(NOW.0 + 3_600_000)))?,
            _ => {}
        }
        threads.push(tid);
    }
    Ok(threads)
}

fn draft(
    id: &str,
    account: AccountId,
    thread: Option<ThreadId>,
    body: &str,
    lifecycle: DraftLifecycle,
) -> NewDraft {
    NewDraft {
        id: DraftId(id.to_owned()),
        account,
        kind: if thread.is_some() {
            DraftKind::Reply
        } else {
            DraftKind::New
        },
        reply_all: false,
        thread,
        target: None,
        started_on_latest: thread.is_some(),
        from: Some(Addr::named("Ana Ames", "ana@acme.test")),
        to: vec![Addr::new("kim@kite.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Draft".to_owned(),
        body_html: body.to_owned(),
        snippet: String::new(),
        quote_html: None,
        attachments: Vec::new(),
        in_reply_to: None,
        references: Vec::new(),
        updated_at: Millis(NOW.0 - 60_000),
        lifecycle,
    }
}

fn fresh(body: &str) -> DraftLifecycle {
    DraftLifecycle::fresh(
        DraftDefaults {
            from: Some(Addr::named("Ana Ames", "ana@acme.test")),
            to: vec![Addr::new("kim@kite.test")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Draft".to_owned(),
            body_html: body.to_owned(),
            attachments: Vec::new(),
        },
        None,
    )
}

fn seed_drafts(
    tx: &mut WriteTx<'_>,
    ana: AccountId,
    ben: AccountId,
    threads: &[ThreadId],
) -> Result<Vec<DraftId>, StoreError> {
    let mut remote = DraftLifecycle::kept();
    remote.gmail_draft_id = Some(GmailDraftId("gd-remote".to_owned()));
    remote.gmail_change_skipped = true;
    let mut created = fresh("");
    created.gmail_create_sent = true;
    let mut fresh_remote = fresh("");
    fresh_remote.gmail_draft_id = Some(GmailDraftId("gd-fresh".to_owned()));
    let mut waiting = fresh("");
    waiting.waits_for = Some(DraftWait::TargetBody);
    let mut invalid = draft("d-invalid", ana, None, "<p>x</p>", DraftLifecycle::kept());
    invalid.to = vec![Addr::new("not an address")];
    let mut nobody = draft("d-nobody", ana, None, "<p>x</p>", DraftLifecycle::kept());
    nobody.to = Vec::new();

    let all = vec![
        draft("d-untouched", ana, None, "", fresh("")),
        draft("d-touched", ana, None, "<p>Hello</p>", fresh("")),
        draft("d-kept", ana, None, "<p>Kept</p>", DraftLifecycle::kept()),
        draft("d-remote", ana, Some(threads[0]), "<p>Remote</p>", remote),
        draft("d-created", ana, None, "", created),
        draft("d-fresh-remote", ana, None, "", fresh_remote),
        draft("d-waiting", ana, Some(threads[1]), "", waiting),
        draft("d-ben", ben, None, "<p>Ben</p>", DraftLifecycle::kept()),
        draft(
            "d-sending",
            ana,
            Some(threads[2]),
            "<p>Go</p>",
            DraftLifecycle::kept(),
        ),
        draft(
            "d-sent",
            ana,
            Some(threads[3]),
            "<p>Gone</p>",
            DraftLifecycle::kept(),
        ),
        draft(
            "d-waiting-send",
            ana,
            None,
            "<p>Soon</p>",
            DraftLifecycle::kept(),
        ),
        draft(
            "d-sent-arrived",
            ana,
            Some(threads[1]),
            "<p>In</p>",
            DraftLifecycle::kept(),
        ),
        invalid,
        nobody,
    ];
    let mut ids = Vec::new();
    for d in all {
        tx.put_draft(&d.as_write())?;
        ids.push(d.id);
    }
    Ok(ids)
}

struct OutboxSeed<'a> {
    draft: &'a str,
    thread: Option<ThreadId>,
    state: OutboxState,
    sent: Option<&'a str>,
    undo: i64,
    gmail_draft: Option<&'a str>,
}

#[expect(
    clippy::too_many_lines,
    reason = "one literal row per outbox state the stream starts from"
)]
fn seed_outbox(
    tx: &mut WriteTx<'_>,
    ana: AccountId,
    threads: &[ThreadId],
) -> Result<Vec<(OutboxId, UndoEntryId)>, StoreError> {
    let rows = [
        OutboxSeed {
            draft: "d-waiting-send",
            thread: None,
            state: OutboxState::Waiting,
            sent: None,
            undo: -1,
            gmail_draft: None,
        },
        OutboxSeed {
            draft: "d-sending",
            thread: Some(threads[2]),
            state: OutboxState::Sending,
            sent: None,
            undo: -2,
            gmail_draft: Some("gd-sending"),
        },
        OutboxSeed {
            draft: "d-sent",
            thread: Some(threads[3]),
            state: OutboxState::Sent,
            sent: Some("not-arrived"),
            undo: -3,
            gmail_draft: None,
        },
        OutboxSeed {
            draft: "d-sent-arrived",
            thread: Some(threads[1]),
            state: OutboxState::Sent,
            sent: Some("ana-m-1-0"),
            undo: -4,
            gmail_draft: None,
        },
    ];
    let mut seeded = Vec::new();
    for row in rows {
        let draft = DraftId(row.draft.to_owned());
        let gmail_draft_id = row.gmail_draft.map(|id| GmailDraftId(id.to_owned()));
        let id = tx.insert_outbox(NewOutbox {
            account: ana,
            draft: draft.clone(),
            thread: row.thread,
            send_after: Millis(NOW.0 - 20_000),
            gmail_draft_id: gmail_draft_id.as_ref(),
        })?;
        tx.update_outbox(&OutboxItem {
            id,
            account: ana,
            draft,
            thread: row.thread,
            send_after: Millis(NOW.0 - 20_000),
            state: row.state,
            gmail_draft_id,
            sent_message_id: row.sent.map(|id| GmailMessageId(id.to_owned())),
            undo_requested: false,
            toast_closed: false,
            delayed: false,
            rev: Rev(0),
        })?;
        tx.record_undo(
            UndoEntryId(row.undo),
            ana,
            Some(id),
            &UndoAction::Send { outbox: id },
        )?;
        seeded.push((id, UndoEntryId(row.undo)));
    }
    Ok(seeded)
}

fn seed(path: &Path) -> Seeded {
    with_write_tx(path, |tx| {
        let ana = tx.create_account("ana@acme.test", "Ana Ames")?.id;
        let ben = tx.create_account("ben@kite.test", "Ben Kite")?.id;
        let labels = vec![LabelId("L_work".to_owned()), LabelId("L_home".to_owned())];
        tx.create_local_label(ana, &labels[0], "Work")?;
        tx.create_local_label(ana, &labels[1], "Home")?;
        let mut threads = seed_mail(tx, ana, "ana", 16)?;
        threads.extend(seed_mail(tx, ben, "ben", 4)?);
        let split_infos: Vec<SplitInfo> = tx
            .read()
            .splits(ana)?
            .into_iter()
            .map(|s| SplitInfo {
                id: s.id,
                name: s.name,
                kind: s.kind,
                query: s.query,
                enabled: s.enabled,
                hide_when_empty: s.hide_when_empty,
            })
            .collect();
        let splits: Vec<SplitId> = split_infos.iter().map(|s| s.id).collect();
        tx.set_pin(ana, PinKind::Sender, "kim@kite.test", splits[0])?;
        let drafts = seed_drafts(tx, ana, ben, &threads)?;
        let sends = seed_outbox(tx, ana, &threads)?;
        let outbox = sends.iter().map(|(id, _)| *id).collect();
        let undo = sends.iter().map(|(_, entry)| (ana, *entry)).collect();
        let mut notices = Vec::new();
        for kind in [NoticeKind::Rejected, NoticeKind::SendFailed] {
            notices.push(tx.add_notice(&NewNotice {
                account: ana,
                kind,
                message: "Seeded",
                draft: None,
                thread: Some(threads[0]),
            })?);
        }
        tx.set_connected(ana, true)?;
        tx.set_connected(ben, true)?;
        Ok(Seeded {
            ana,
            ben,
            threads,
            labels,
            splits,
            split_infos,
            drafts,
            outbox,
            notices,
            undo,
        })
    })
    .unwrap()
}

struct Side {
    _dir: tempfile::TempDir,
    writer: Writer<WriterState>,
    effects: UnboundedReceiver<(Effect, Busy)>,
    messages: Arc<Mutex<Vec<ChannelMessage>>>,
}

#[derive(Debug, PartialEq)]
struct Observed {
    result: Result<String, String>,
    effects: Vec<Effect>,
    rejected: Vec<ActionNo>,
    messages: Vec<String>,
    registry: String,
    tables: Vec<String>,
}

fn is_uuid(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().all(|(idx, byte)| {
        if matches!(idx, 8 | 13 | 18 | 23) {
            *byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    })
}

fn mask_uuids(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut from = 0;
    let mut at = 0;
    while at + 36 <= bytes.len() {
        if is_uuid(&bytes[at..at + 36]) {
            out.push_str(&line[from..at]);
            out.push_str("<uuid>");
            at += 36;
            from = at;
        } else {
            at += 1;
        }
    }
    out.push_str(&line[from..]);
    out
}

fn first_difference(old: &Observed, new: &Observed) -> String {
    if old.result != new.result {
        return format!("result: old {:?}, new {:?}", old.result, new.result);
    }
    if old.effects != new.effects {
        return format!("effects: old {:?}, new {:?}", old.effects, new.effects);
    }
    if old.messages != new.messages {
        return format!("messages: old {:?}, new {:?}", old.messages, new.messages);
    }
    if old.registry != new.registry {
        return "registry".to_owned();
    }
    let only_old: Vec<&String> = old
        .tables
        .iter()
        .filter(|l| !new.tables.contains(l))
        .collect();
    let only_new: Vec<&String> = new
        .tables
        .iter()
        .filter(|l| !old.tables.contains(l))
        .collect();
    format!("tables: only old {only_old:#?}, only new {only_new:#?}")
}

impl Side {
    fn open(seed_dir: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(seed_dir).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
        }
        let (bus, effects) = EffectBus::new(Activity::new());
        let messages: Arc<Mutex<Vec<ChannelMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&messages);
        let channel = Arc::new(Mutex::new(Some(ChannelSink::new(move |msg| {
            sink.lock().push(msg);
        }))));
        let state = WriterState::new(ActionNo(0), Rev(0), true, Clock::manual(NOW), bus, channel);
        let writer = Writer::start(
            &dir.path().join("mail.db"),
            state,
            WriterState::on_commit,
            WriterState::on_rollback,
        )
        .unwrap();
        Self {
            _dir: dir,
            writer,
            effects,
            messages,
        }
    }

    fn observe(&mut self, result: Result<String, StoreError>) -> Observed {
        let mut effects = Vec::new();
        while let Ok((effect, _busy)) = self.effects.try_recv() {
            effects.push(effect);
        }
        let sent: Vec<ChannelMessage> = std::mem::take(&mut *self.messages.lock());
        let rejected = sent
            .iter()
            .flat_map(|m| m.rejected.iter().map(|r| r.n))
            .collect();
        let messages = sent.iter().map(|m| mask_uuids(&format!("{m:?}"))).collect();
        let (registry, tables) = self
            .writer
            .call(StorePriority::Sync, |tx, state| {
                Ok::<_, StoreError>((format!("{:?}", state.registry), tx.read().dump()?))
            })
            .wait()
            .unwrap();
        Observed {
            result: result.map_err(|err| err.to_string()),
            effects,
            rejected,
            messages,
            registry: mask_uuids(&registry),
            tables: tables.iter().map(|line| mask_uuids(line)).collect(),
        }
    }

    fn labels_gen(&self) -> [u64; 2] {
        self.writer
            .call(StorePriority::Sync, |_tx, state| {
                Ok::<_, StoreError>(
                    [AccountId(1), AccountId(2)].map(|a| state.freshness.labels_gen(a)),
                )
            })
            .wait()
            .unwrap()
    }
}

fn refused_labels_with_apply(step: &Step, old: &Observed) -> u64 {
    let Step::Batch(batch) = step else {
        return 0;
    };
    let count = batch
        .iter()
        .filter(|item| {
            old.rejected.contains(&item.n)
                && matches!(item.action, Ok(Action::CreateLabel { apply: Some(_), .. }))
        })
        .count();
    u64::try_from(count).unwrap()
}

#[derive(Debug, Clone)]
enum Step {
    Batch(Vec<Submitted>),
    Wake,
    Sweep,
    Restore(OutboxId, Option<OutboxNotice>),
    Mark {
        outbox: OutboxId,
        state: OutboxState,
        sent: Option<GmailMessageId>,
        undo_requested: bool,
        toast_closed: bool,
    },
}

fn mark_outbox(tx: &mut WriteTx<'_>, step: Step) -> Result<String, StoreError> {
    let Step::Mark {
        outbox,
        state,
        sent,
        undo_requested,
        toast_closed,
    } = step
    else {
        return Ok(String::new());
    };
    let Some(mut rec) = tx.read().outbox_row(outbox)? else {
        return Ok("no row".to_owned());
    };
    rec.item.state = state;
    rec.item.sent_message_id = sent;
    rec.item.undo_requested = undo_requested;
    rec.item.toast_closed = toast_closed;
    tx.update_outbox(&rec.item)?;
    Ok("marked".to_owned())
}

fn run_old(side: &mut Side, step: Step) -> Observed {
    let result = side
        .writer
        .call(StorePriority::Ui, move |tx, state| match step {
            Step::Batch(batch) => {
                actions_old::apply_batch(tx, state, batch).map(|()| String::new())
            }
            Step::Wake => actions_old::wake_due_snoozes(tx, state, NOW).map(|n| n.to_string()),
            Step::Sweep => {
                actions_old::sweep_crashed_drafts(tx, state, NOW).map(|()| String::new())
            }
            Step::Restore(outbox, notice) => {
                actions_old::restore_draft_from_outbox(tx, state, outbox, notice.as_ref())
                    .map(|()| String::new())
            }
            mark @ Step::Mark { .. } => mark_outbox(tx, mark),
        })
        .wait();
    side.observe(result)
}

fn run_new(side: &mut Side, step: Step) -> Observed {
    let result = side
        .writer
        .call(StorePriority::Ui, move |tx, state| match step {
            Step::Batch(batch) => actions::apply_batch(tx, state, batch).map(|()| String::new()),
            Step::Wake => {
                let (woken, effects) = crate::app::usecases::snooze::wake_due_snoozes(
                    &interpreter::EngineView(tx.read()),
                    NOW,
                )?;
                interpreter::execute_effects(tx, state, effects)?;
                Ok(woken.to_string())
            }
            Step::Sweep => super::sweep_crashed(tx, state, NOW).map(|()| String::new()),
            Step::Restore(outbox, notice) => {
                actions::restore_draft_from_outbox(tx, state, outbox, notice.as_ref())
                    .map(|()| String::new())
            }
            mark @ Step::Mark { .. } => mark_outbox(tx, mark),
        })
        .wait();
    side.observe(result)
}

struct Stream {
    rng: Rng,
    seeded: Seeded,
    n: i64,
    made_drafts: usize,
    made_labels: usize,
    subs: usize,
    next_outbox: i64,
}

const KINDS: [ModifyKind; 11] = [
    ModifyKind::Done,
    ModifyKind::ReturnToInbox,
    ModifyKind::Snooze,
    ModifyKind::Trash,
    ModifyKind::Spam,
    ModifyKind::Star,
    ModifyKind::Unstar,
    ModifyKind::Read,
    ModifyKind::Unread,
    ModifyKind::Label,
    ModifyKind::RemoveLabel,
];

impl Stream {
    fn account(&mut self) -> AccountId {
        match self.rng.below(10) {
            0 => AccountId(99),
            1 | 2 => self.seeded.ben,
            _ => self.seeded.ana,
        }
    }

    fn thread(&mut self) -> ThreadId {
        if self.rng.chance(5) {
            ThreadId(9_999)
        } else {
            let threads = self.seeded.threads.clone();
            self.rng.pick(&threads)
        }
    }

    fn label(&mut self) -> LabelId {
        let mut pool = self.seeded.labels.clone();
        pool.extend(
            ["INBOX", "UNREAD", "STARRED", "TRASH", "SPAM", "IMPORTANT"]
                .map(|l| LabelId(l.to_owned())),
        );
        self.rng.pick(&pool)
    }

    fn draft_id(&mut self) -> DraftId {
        let mut pool = self.seeded.drafts.clone();
        pool.extend((0..self.made_drafts).map(|i| DraftId(format!("d-new-{i}"))));
        pool.push(DraftId("d-missing".to_owned()));
        self.rng.pick(&pool)
    }

    fn custom_split(&mut self) -> SplitId {
        let first = self.seeded.splits.len() + 1;
        SplitId(i64::try_from(first + self.rng.below(12)).unwrap())
    }

    fn outbox_id(&mut self) -> OutboxId {
        OutboxId(
            i64::try_from(
                self.rng
                    .below(usize::try_from(self.next_outbox).unwrap() + 2),
            )
            .unwrap(),
        )
    }

    fn modify(&mut self) -> ModifyAction {
        let kind = self.rng.pick(&KINDS);
        let named = |ids: &[&str]| {
            ids.iter()
                .map(|l| LabelId((*l).to_owned()))
                .collect::<Vec<_>>()
        };
        let (mut add, mut remove) = match kind {
            ModifyKind::Done | ModifyKind::Snooze => (Vec::new(), named(&["INBOX"])),
            ModifyKind::ReturnToInbox => (named(&["INBOX"]), named(&["TRASH", "SPAM"])),
            ModifyKind::Trash => (named(&["TRASH"]), named(&["INBOX"])),
            ModifyKind::Spam => (named(&["SPAM"]), named(&["INBOX"])),
            ModifyKind::Star => (named(&["STARRED"]), Vec::new()),
            ModifyKind::Unstar => (Vec::new(), named(&["STARRED"])),
            ModifyKind::Read => (Vec::new(), named(&["UNREAD"])),
            ModifyKind::Unread => (named(&["UNREAD"]), Vec::new()),
            ModifyKind::Label => (vec![self.label()], Vec::new()),
            ModifyKind::RemoveLabel => (Vec::new(), vec![self.label()]),
        };
        if self.rng.chance(10) {
            add.push(self.label());
        }
        if self.rng.chance(10) {
            remove.push(self.label());
        }
        if self.rng.chance(5) {
            let both = self.label();
            add.push(both.clone());
            remove.push(both);
        }
        let mut threads: Vec<ThreadId> = (0..=self.rng.below(4)).map(|_| self.thread()).collect();
        if self.rng.chance(20) {
            let again = threads[0];
            threads.push(again);
        }
        let snooze = match (kind, self.rng.below(10)) {
            (ModifyKind::Snooze, _) | (_, 0) => Some(SnoozeChange::Set(Millis(
                NOW.0 + 1_000 * i64::try_from(self.rng.below(5)).unwrap(),
            ))),
            (_, 1) => Some(SnoozeChange::Clear),
            _ => None,
        };
        ModifyAction {
            account: self.account(),
            kind,
            threads,
            add,
            remove,
            snooze,
            undoable: self.rng.chance(70),
        }
    }

    fn fields(&mut self) -> DraftFields {
        let bodies = ["", "<p>Hello</p>", "<p> </p>", "<p>Edited</p>"];
        let tos = ["kim@kite.test", "not an address", "lee@oak.test"];
        let to_count = self.rng.below(3);
        DraftFields {
            from: self
                .rng
                .chance(50)
                .then(|| Addr::named("Ana Ames", "ana@acme.test")),
            to: (0..to_count)
                .map(|_| Addr::new(self.rng.pick(&tos)))
                .collect(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: if self.rng.chance(50) {
                "Draft"
            } else {
                "Changed"
            }
            .to_owned(),
            body_html: self.rng.pick(&bodies).to_owned(),
            attachments: if self.rng.chance(15) {
                vec![DraftAttachment {
                    id: "att-1".to_owned(),
                    filename: "a.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    size: 3,
                    path: Some("/tmp/a.txt".to_owned()),
                    source: None,
                }]
            } else {
                Vec::new()
            },
        }
    }

    fn sub_key(&mut self) -> SubKey {
        let account = self.account();
        match self.rng.below(7) {
            0 => SubKey::App,
            1 => SubKey::Account { account },
            2 => SubKey::List {
                account,
                view: self
                    .rng
                    .pick(&[View::Inbox, View::Done, View::Snoozed, View::Drafts]),
            },
            3 => SubKey::Search {
                account,
                query: "topic".to_owned(),
            },
            4 | 5 => SubKey::Conversation {
                thread: self.thread(),
                trash_mode: false,
                open: self.rng.chance(50),
            },
            _ => SubKey::Composer {
                draft: self.draft_id(),
            },
        }
    }

    fn sub_id(&mut self) -> SubId {
        SubId(format!("s{}", self.rng.below(self.subs + 2)))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per action shape the stream can produce"
    )]
    fn action(&mut self, n: i64) -> Action {
        match self.rng.below(34) {
            0..=9 => {
                let m = self.modify();
                if m.undoable {
                    self.seeded.undo.push((m.account, UndoEntryId(n)));
                }
                Action::Modify(m)
            }
            10..=12 => {
                let pool = self.seeded.undo.clone();
                let (account, entry) = if self.rng.chance(10) {
                    (self.seeded.ana, UndoEntryId(77_777))
                } else {
                    self.rng.pick(&pool)
                };
                Action::Undo { account, entry }
            }
            13 => {
                let id = if self.rng.chance(15) {
                    self.seeded.labels[0].clone()
                } else {
                    self.made_labels += 1;
                    LabelId(format!("local-{}", self.made_labels))
                };
                let apply = self.rng.chance(50).then(|| {
                    let mut m = self.modify();
                    m.add.push(id.clone());
                    m
                });
                self.seeded.labels.push(id.clone());
                Action::CreateLabel {
                    account: self.account(),
                    id,
                    name: self.rng.pick(&["  Work  ", "", "Later"]).to_owned(),
                    apply,
                }
            }
            14 | 15 => {
                let account = self.account();
                self.seeded.undo.push((account, UndoEntryId(n)));
                let splits = self.seeded.splits.clone();
                Action::Pin {
                    account,
                    kind: self
                        .rng
                        .pick(&[PinKind::Sender, PinKind::Domain, PinKind::Label]),
                    value: self
                        .rng
                        .pick(&["  Kim@Kite.test ", "KITE.test", "L_work", "lee@oak.test"])
                        .to_owned(),
                    split: if self.rng.chance(8) {
                        SplitId(9_999)
                    } else if self.rng.chance(30) {
                        self.custom_split()
                    } else {
                        self.rng.pick(&splits)
                    },
                }
            }
            16 => {
                let queries = ["from:kim@kite.test", "is:list", "(", "", "label:L_work"];
                let mut splits = self.seeded.split_infos.clone();
                for _ in 0..self.rng.below(3) {
                    let existing = self.rng.chance(50);
                    splits.insert(
                        0,
                        SplitInfo {
                            id: if existing {
                                self.custom_split()
                            } else {
                                SplitId(0)
                            },
                            name: self.rng.pick(&["Custom", "Renamed"]).to_owned(),
                            kind: SplitKind::Custom,
                            query: self.rng.pick(&queries).to_owned(),
                            enabled: self.rng.chance(80),
                            hide_when_empty: self.rng.chance(20),
                        },
                    );
                }
                let deleted = (0..self.rng.below(2))
                    .map(|_| self.custom_split())
                    .collect();
                Action::SaveSplits {
                    account: self.account(),
                    splits,
                    deleted,
                }
            }
            17 => Action::SetSetting(if self.rng.chance(50) {
                Setting::RemoteImages {
                    on: self.rng.chance(50),
                }
            } else {
                Setting::Muted {
                    account: self.account(),
                    on: self.rng.chance(50),
                }
            }),
            18..=20 => {
                self.subs += 1;
                Action::Subscribe {
                    sub: self.sub_id(),
                    key: self.sub_key(),
                }
            }
            21 => Action::Unsubscribe { sub: self.sub_id() },
            22 => Action::MoreResults { sub: self.sub_id() },
            23 => {
                let pool = self.seeded.notices.clone();
                Action::AckNotice {
                    notice: if self.rng.chance(30) {
                        NoticeId(4_242)
                    } else {
                        self.rng.pick(&pool)
                    },
                }
            }
            24 | 25 => {
                let draft = DraftId(format!("d-new-{}", self.made_drafts));
                self.made_drafts += 1;
                let kind = self
                    .rng
                    .pick(&[DraftKind::New, DraftKind::Reply, DraftKind::Forward]);
                Action::SaveDraft {
                    draft,
                    save: DraftSave::Create {
                        account: self.account(),
                        kind,
                        reply_all: self.rng.chance(30),
                        thread: (kind != DraftKind::New).then(|| self.thread()),
                        target: None,
                        started_on_latest: true,
                    },
                }
            }
            26 | 27 => Action::SaveDraft {
                draft: self.draft_id(),
                save: DraftSave::Update {
                    fields: self.fields(),
                    rev: Rev(i64::try_from(self.rng.below(50)).unwrap()),
                },
            },
            28 => Action::CloseComposer {
                draft: self.draft_id(),
            },
            29 | 30 => {
                self.seeded.undo.push((self.seeded.ana, UndoEntryId(n)));
                self.next_outbox += 1;
                Action::SendDraft {
                    draft: self.draft_id(),
                }
            }
            31 => Action::DiscardDraft {
                draft: self.draft_id(),
            },
            32 => Action::CloseToast {
                outbox: self.outbox_id(),
            },
            _ => {
                if self.rng.chance(15) {
                    Action::Reset
                } else if self.rng.chance(4) {
                    Action::RemoveAccount {
                        account: AccountId(99),
                    }
                } else {
                    Action::Subscribe {
                        sub: self.sub_id(),
                        key: SubKey::App,
                    }
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per kind of step the stream can take"
    )]
    fn step(&mut self, idx: usize) -> Step {
        let leaving = match idx {
            REMOVE_BEN_AT => Some(self.seeded.ben),
            REMOVE_ANA_AT => Some(self.seeded.ana),
            _ => None,
        };
        if let Some(account) = leaving {
            self.n += 1;
            return Step::Batch(vec![Submitted::from(NumberedAction {
                n: ActionNo(self.n),
                action: Action::RemoveAccount { account },
            })]);
        }
        match self.rng.below(40) {
            3 | 4 => {
                let state = self.rng.pick(&[
                    OutboxState::Waiting,
                    OutboxState::Sending,
                    OutboxState::Sent,
                ]);
                Step::Mark {
                    outbox: self.outbox_id(),
                    state,
                    sent: (state == OutboxState::Sent && self.rng.chance(70)).then(|| {
                        GmailMessageId(
                            self.rng
                                .pick(&["ana-m-0-0", "ana-m-2-1", "ana-m-5-0", "not-arrived"])
                                .to_owned(),
                        )
                    }),
                    undo_requested: self.rng.chance(20),
                    toast_closed: self.rng.chance(20),
                }
            }
            0 => Step::Wake,
            1 => Step::Sweep,
            2 => {
                let notice = match self.rng.below(3) {
                    0 => None,
                    1 => Some(OutboxNotice::Undone),
                    _ => Some(OutboxNotice::Failed("Rejected by Gmail".to_owned())),
                };
                Step::Restore(self.outbox_id(), notice)
            }
            _ => {
                let size = 1 + self.rng.below(3);
                let mut batch = Vec::new();
                for _ in 0..size {
                    self.n += 1;
                    let n = if self.rng.chance(3) {
                        self.n - 1
                    } else {
                        self.n
                    };
                    let action = self.action(n);
                    batch.push(Submitted::from(NumberedAction {
                        n: ActionNo(n),
                        action,
                    }));
                }
                Step::Batch(batch)
            }
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "seeds, runs both sides step by step and checks coverage in one place"
)]
fn migrated_rules_leave_every_table_effect_and_message_as_the_old_handlers_did() {
    let seed_dir = tempfile::tempdir().unwrap();
    let seeded = seed(&seed_dir.path().join("mail.db"));
    let mut old = Side::open(seed_dir.path());
    let mut new = Side::open(seed_dir.path());
    let next_outbox = i64::try_from(seeded.outbox.len()).unwrap();
    let mut stream = Stream {
        rng: Rng(0x9E37_79B9_7F4A_7C15),
        seeded,
        n: 0,
        made_drafts: 0,
        made_labels: 0,
        subs: 0,
        next_outbox,
    };

    let mut refused = 0usize;
    let mut aborted = 0usize;
    let mut kinds: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut stale_bumps = [0u64; 2];
    let mut stale_bumps_seen = 0u64;
    for idx in 0..STEPS {
        let step = stream.step(idx);
        let before = run_old(&mut old, step.clone());
        let after = run_new(&mut new, step.clone());
        refused += before.rejected.len();
        for effect in &before.effects {
            let name = format!("{effect:?}");
            let name = name
                .split(['(', ' ', '{'])
                .next()
                .unwrap_or_default()
                .to_owned();
            *kinds.entry(name).or_insert(0usize) += 1;
        }
        aborted += usize::from(before.result.is_err());
        assert!(
            after == before,
            "step {idx} diverged in {}\nstep: {step:?}",
            first_difference(&before, &after)
        );

        let allowed = refused_labels_with_apply(&step, &before);
        let old_gen = old.labels_gen();
        let new_gen = new.labels_gen();
        for account in 0..2 {
            if old_gen[account] == 0 && new_gen[account] == 0 {
                stale_bumps[account] = 0;
                continue;
            }
            let extra = old_gen[account] - new_gen[account];
            assert!(
                extra >= stale_bumps[account] && extra <= stale_bumps[account] + allowed,
                "step {idx}: labels generation old {old_gen:?} new {new_gen:?}, {allowed} refused label creations\nstep: {step:?}"
            );
            stale_bumps_seen += extra - stale_bumps[account];
            stale_bumps[account] = extra;
        }
    }
    for kind in EFFECTS_EXPECTED {
        assert!(
            kinds.contains_key(kind),
            "the stream never produced the effect {kind}; saw {kinds:?}"
        );
    }
    assert!(refused > 50, "the stream exercised only {refused} refusals");
    assert!(
        aborted > 5,
        "the stream exercised only {aborted} aborted batches"
    );
    assert!(
        stale_bumps_seen > 0,
        "the accepted difference (labels generation kept after a refused label creation) never showed"
    );
    old.writer.stop().wait().unwrap();
    new.writer.stop().wait().unwrap();
}
