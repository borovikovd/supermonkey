use std::cmp::Reverse;
use std::collections::HashMap;

use supermonkey_lib::impl_::store::{NewMessage, StoreError, WriteTx, with_write_tx};
use supermonkey_lib::spec::contract::Intent;
use supermonkey_lib::spec::mail::{MessageFacts, Thread, ThreadState};
use supermonkey_lib::spec::triage::Edit;
use supermonkey_lib::spec::views::Order;
use supermonkey_lib::spec::vocabulary::{
    AccountId, Addr, GmailMessageId, GmailThreadId, HistoryId, LabelId, LabelSet, Millis,
    OTHER_POSITION, SplitId, ThreadId, View,
};

const LABELS: [&str; 10] = [
    "INBOX",
    "UNREAD",
    "STARRED",
    "SENT",
    "TRASH",
    "SPAM",
    "IMPORTANT",
    "CATEGORY_PROMOTIONS",
    "L_work",
    "L_home",
];

struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u32) -> u32 {
        u32::try_from(self.next() % u64::from(n)).unwrap_or(0)
    }
}

struct Seeded {
    id: ThreadId,
    thread: Thread,
    snoozed_until: Option<Millis>,
}

fn new_message(rng: &mut Rng, thread: u32, idx: u32) -> NewMessage {
    let is_draft = rng.below(8) == 0;
    let mut labels = LabelSet::new();
    for label in LABELS {
        if rng.below(4) == 0 {
            labels.insert(LabelId(label.to_owned()));
        }
    }
    let from = if rng.below(3) == 0 {
        Addr::named("Ana Ames", "ana@acme.test")
    } else {
        Addr::named("Kim Kite", "kim@kite.test")
    };
    NewMessage {
        gmail_id: GmailMessageId(format!("m-{thread}-{idx}")),
        date: Millis(1_700_000_000_000 + i64::from(rng.below(6)) * 60_000),
        from,
        to: vec![Addr::named("Ana Ames", "ana@acme.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: format!("Topic {thread}"),
        snippet: format!("Snippet {thread}-{idx}"),
        message_id_hdr: None,
        in_reply_to: None,
        references: Vec::new(),
        is_list: rng.below(5) == 0,
        is_draft,
        sm_draft_id: None,
        labels,
        has_attachments: Some(false),
    }
}

fn seed(
    tx: &mut WriteTx<'_>,
    rng: &mut Rng,
    account: AccountId,
) -> Result<Vec<Seeded>, StoreError> {
    let mut seeded = Vec::new();
    for t in 0..40_u32 {
        let id = tx.place_thread(
            account,
            &GmailThreadId(format!("t-{t}")),
            Some(HistoryId(1)),
        )?;
        let mut facts = Vec::new();
        for idx in 0..=rng.below(3) {
            let new = new_message(rng, t, idx);
            let message = tx.upsert_message(account, id, &new)?;
            facts.push(MessageFacts {
                id: message,
                gmail_id: new.gmail_id,
                date: new.date,
                from: new.from,
                to: new.to,
                cc: new.cc,
                bcc: new.bcc,
                reply_to: new.reply_to,
                subject: new.subject,
                snippet: new.snippet,
                message_id_hdr: new.message_id_hdr,
                in_reply_to: new.in_reply_to,
                references: new.references,
                is_list: new.is_list,
                is_draft: new.is_draft,
                has_attachments: false,
                labels: new.labels,
            });
        }
        tx.derive_thread(id)?;
        let snoozed_until = match rng.below(3) {
            0 => Some(Millis(1_800_000_000_000 + i64::from(rng.below(4)))),
            _ => None,
        };
        if snoozed_until.is_some() {
            tx.set_thread_snooze(id, snoozed_until)?;
        }
        seeded.push(Seeded {
            id,
            thread: Thread::new(facts),
            snoozed_until,
        });
    }
    Ok(seeded)
}

fn expected(view: &View, seeded: &[Seeded], positions: &HashMap<ThreadId, i32>) -> Vec<ThreadId> {
    let Some(listing) = view.listing() else {
        return Vec::new();
    };
    let mut rows: Vec<(ThreadId, Millis, Option<Millis>, i32)> = seeded
        .iter()
        .filter_map(|s| {
            let digest = s.thread.digest()?;
            listing.admits(&digest, s.snoozed_until.is_some()).then(|| {
                let position = positions.get(&s.id).copied().unwrap_or(OTHER_POSITION);
                (s.id, digest.sort_time, s.snoozed_until, position)
            })
        })
        .collect();
    match listing.order() {
        Order::NewestFirst => rows.sort_by_key(|r| (Reverse(r.1), Reverse(r.0))),
        Order::BySplitThenNewest => rows.sort_by_key(|r| (r.3, Reverse(r.1), Reverse(r.0))),
        Order::SoonestWakeFirst => rows.sort_by_key(|r| (r.2, Reverse(r.0))),
    }
    rows.into_iter().map(|r| r.0).collect()
}

#[test]
fn every_view_query_lists_what_the_views_table_says_in_its_order() {
    let views = [
        View::Inbox,
        View::Done,
        View::AllMail,
        View::Snoozed,
        View::Starred,
        View::Sent,
        View::Trash,
        View::Spam,
        View::Label {
            label: LabelId("L_work".to_owned()),
        },
    ];
    let mut listed = 0usize;
    for round in 0..25_u64 {
        let dir = tempfile::tempdir().unwrap();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (round + 1));
        let outcome = with_write_tx(&dir.path().join("mail.db"), |tx| {
            let account = tx.create_account("ana@acme.test", "Ana Ames")?.id;
            tx.create_local_label(account, &LabelId("L_work".to_owned()), "Work")?;
            tx.create_local_label(account, &LabelId("L_home".to_owned()), "Home")?;
            let seeded = seed(tx, &mut rng, account)?;
            let by_split: HashMap<SplitId, i32> = tx
                .read()
                .splits(account)?
                .into_iter()
                .map(|s| (s.id, s.position))
                .collect();
            let mut positions = HashMap::new();
            for s in &seeded {
                if let Some(row) = tx.read().thread_row(s.id)?
                    && let Some(position) = row.split.and_then(|split| by_split.get(&split))
                {
                    positions.insert(s.id, *position);
                }
            }
            let mut queried = Vec::new();
            for view in &views {
                let ids: Vec<ThreadId> = tx
                    .read()
                    .view_threads(account, view)?
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect();
                queried.push(ids);
            }
            Ok((seeded, positions, queried))
        });
        let (seeded, positions, queried) = outcome.unwrap();
        for (view, ids) in views.iter().zip(queried) {
            listed += ids.len();
            assert_eq!(
                ids,
                expected(view, &seeded, &positions),
                "round {round}: {view:?} lists different threads or a different order"
            );
        }
    }
    assert!(listed > 1_000, "the rounds listed only {listed} rows");
}

fn label(id: &str) -> LabelId {
    LabelId(id.to_owned())
}

fn named_views() -> [(&'static str, View); 10] {
    [
        ("inbox", View::Inbox),
        ("done", View::Done),
        ("all", View::AllMail),
        ("snoozed", View::Snoozed),
        ("starred", View::Starred),
        ("sent", View::Sent),
        ("trash", View::Trash),
        ("spam", View::Spam),
        (
            "work",
            View::Label {
                label: label("L_work"),
            },
        ),
        ("drafts", View::Drafts),
    ]
}

fn left_by(intent: &Intent) -> Vec<&'static str> {
    let edit = intent.edit();
    named_views()
        .into_iter()
        .filter(|(_, view)| view.loses(&edit))
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn a_triaged_thread_leaves_these_views_at_once() {
    let none: [&str; 0] = [];
    let until = Millis(1);
    assert_eq!(left_by(&Intent::Done), ["inbox", "snoozed"]);
    assert_eq!(
        left_by(&Intent::ReturnToInbox),
        ["done", "snoozed", "trash", "spam"]
    );
    assert_eq!(left_by(&Intent::Snooze { until }), ["inbox", "done"]);
    assert_eq!(
        left_by(&Intent::Trash),
        [
            "inbox", "done", "all", "snoozed", "starred", "sent", "spam", "work"
        ]
    );
    assert_eq!(
        left_by(&Intent::Spam),
        [
            "inbox", "done", "all", "snoozed", "starred", "sent", "trash", "work"
        ]
    );
    assert_eq!(left_by(&Intent::Unstar), ["starred"]);
    assert_eq!(left_by(&Intent::Star), none);
    assert_eq!(left_by(&Intent::Read), none);
    assert_eq!(left_by(&Intent::Unread), none);
    assert_eq!(left_by(&Intent::Seen), none);
    let work = || label("L_work");
    assert_eq!(left_by(&Intent::Label { label: work() }), none);
    assert_eq!(left_by(&Intent::RemoveLabel { label: work() }), ["work"]);
    let home = label("L_home");
    assert_eq!(left_by(&Intent::RemoveLabel { label: home }), none);
    let inbox = label("INBOX");
    assert_eq!(left_by(&Intent::RemoveLabel { label: inbox }), ["inbox"]);
}

fn random_thread(rng: &mut Rng, id: i64) -> ThreadState {
    let count = i64::from(rng.below(4)) + 1;
    let messages = (0..count)
        .map(|i| {
            let labels: Vec<LabelId> = LABELS
                .into_iter()
                .filter(|_| rng.below(3) == 0)
                .map(label)
                .collect();
            crate::msg(id * 10 + i, 100 + i, "kim@kite.test", &labels)
        })
        .collect();
    ThreadState {
        id: ThreadId(id),
        thread: Thread::new(messages),
        snoozed_until: (rng.below(2) == 0).then_some(Millis(5_000)),
    }
}

fn after(now: &ThreadState, edit: &Edit) -> ThreadState {
    let change = edit.on(now);
    let messages = now
        .thread
        .messages()
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if let Some(c) = change.messages.iter().find(|c| c.message == m.id) {
                m.labels = c.apply(&m.labels);
            }
            m
        })
        .collect();
    ThreadState {
        id: now.id,
        thread: Thread::new(messages),
        snoozed_until: change.snooze_after,
    }
}

fn lists(view: &View, state: &ThreadState) -> bool {
    state
        .thread
        .digest()
        .is_some_and(|digest| view.lists(&digest, state.snoozed_until.is_some()))
}

#[test]
fn a_view_that_loses_a_thread_never_lists_it_afterwards() {
    let intents = [
        Intent::Done,
        Intent::ReturnToInbox,
        Intent::Trash,
        Intent::Spam,
        Intent::Snooze {
            until: Millis(9_000),
        },
        Intent::Star,
        Intent::Unstar,
        Intent::Read,
        Intent::Unread,
        Intent::Seen,
        Intent::Label {
            label: label("L_work"),
        },
        Intent::RemoveLabel {
            label: label("L_work"),
        },
        Intent::RemoveLabel {
            label: label("INBOX"),
        },
    ];
    let mut rng = Rng(0x5EED_1234_ABCD);
    let mut lost = 0u32;
    for id in 1..=2_000 {
        let now = random_thread(&mut rng, id);
        for intent in &intents {
            let edit = intent.edit();
            let then = after(&now, &edit);
            for (name, view) in named_views() {
                if lists(&view, &now) && view.loses(&edit) {
                    lost += 1;
                    assert!(!lists(&view, &then), "{intent:?} left {name} listing {id}");
                }
            }
        }
    }
    assert!(lost > 1_000, "only {lost} cases were checked");
}
