use supermonkey_lib::spec::contract::Intent;
use supermonkey_lib::spec::mail::{Thread, ThreadState};
use supermonkey_lib::spec::triage::{
    MessageChange, Scope, SnoozeEdit, ThreadChange, sent_to_gmail, waking,
};
use supermonkey_lib::spec::vocabulary::{
    GmailMessageId, LabelId, MessageId, Millis, SystemLabel, ThreadId,
};

use crate::msg;

fn label(id: &str) -> LabelId {
    LabelId(id.to_owned())
}

fn gmail(ids: &[&str]) -> Vec<GmailMessageId> {
    ids.iter()
        .map(|id| GmailMessageId((*id).to_owned()))
        .collect()
}

fn does(intent: &Intent, add: &[&str], remove: &[&str], snooze: Option<SnoozeEdit>) {
    let edit = intent.edit();
    let ids = |labels: &[&str]| labels.iter().map(|l| label(l)).collect::<Vec<_>>();
    assert_eq!(edit.adds(), ids(add), "{intent:?} adds");
    assert_eq!(edit.removes(), ids(remove), "{intent:?} removes");
    assert_eq!(edit.snooze(), snooze, "{intent:?} snooze");
}

fn inbox_thread_with_a_trashed_message() -> ThreadState {
    let inbox = SystemLabel::Inbox.label_id();
    let trash = SystemLabel::Trash.label_id();
    ThreadState {
        id: ThreadId(7),
        thread: Thread::new(vec![
            msg(1, 100, "a@x.test", std::slice::from_ref(&inbox)),
            msg(2, 200, "b@x.test", std::slice::from_ref(&inbox)),
            msg(3, 300, "c@x.test", std::slice::from_ref(&trash)),
        ]),
        snoozed_until: Some(Millis(500)),
    }
}

#[test]
fn each_intent_adds_and_removes_these_labels() {
    let wake = Some(SnoozeEdit::Clear);
    let until = Millis(9_000);
    does(&Intent::Done, &[], &["INBOX", "UNREAD"], wake);
    does(&Intent::ReturnToInbox, &["INBOX"], &["TRASH", "SPAM"], wake);
    does(&Intent::Trash, &["TRASH"], &["INBOX", "SPAM"], wake);
    does(&Intent::Spam, &["SPAM"], &["INBOX", "TRASH"], wake);
    does(
        &Intent::Snooze { until },
        &[],
        &["INBOX"],
        Some(SnoozeEdit::Set(until)),
    );
    does(&Intent::Star, &["STARRED"], &[], None);
    does(&Intent::Unstar, &[], &["STARRED"], None);
    does(&Intent::Read, &[], &["UNREAD"], None);
    does(&Intent::Seen, &[], &["UNREAD"], None);
    does(&Intent::Unread, &["UNREAD"], &[], None);
    let travel = label("Label_7");
    does(
        &Intent::Label {
            label: travel.clone(),
        },
        &["Label_7"],
        &[],
        None,
    );
    does(
        &Intent::RemoveLabel { label: travel },
        &[],
        &["Label_7"],
        None,
    );
}

#[test]
fn only_mark_unread_is_limited_to_the_latest_message() {
    let travel = label("Label_7");
    assert_eq!(Intent::Unread.edit().scope(), Scope::LatestMessage);
    for intent in [
        Intent::Done,
        Intent::ReturnToInbox,
        Intent::Trash,
        Intent::Spam,
        Intent::Snooze { until: Millis(1) },
        Intent::Star,
        Intent::Unstar,
        Intent::Read,
        Intent::Seen,
        Intent::Label {
            label: travel.clone(),
        },
        Intent::RemoveLabel { label: travel },
    ] {
        assert_eq!(intent.edit().scope(), Scope::WholeThread, "{intent:?}");
    }
}

#[test]
fn only_marking_read_on_open_is_not_undoable() {
    let travel = label("Label_7");
    assert!(!Intent::Seen.undoable(), "opening a conversation");
    for intent in [
        Intent::Done,
        Intent::ReturnToInbox,
        Intent::Trash,
        Intent::Spam,
        Intent::Snooze { until: Millis(1) },
        Intent::Star,
        Intent::Unstar,
        Intent::Read,
        Intent::Unread,
        Intent::Label {
            label: travel.clone(),
        },
        Intent::RemoveLabel { label: travel },
    ] {
        assert!(intent.undoable(), "{intent:?}");
    }
}

#[test]
fn mark_unread_changes_only_the_latest_message_outside_trash() {
    let now = inbox_thread_with_a_trashed_message();
    let unread = Intent::Unread.edit();
    let marked = unread.on(&now);
    assert_eq!(marked.messages.len(), 1, "one message");
    assert_eq!(marked.messages[0].message, MessageId(2), "the latest live");
    assert_eq!(
        sent_to_gmail(&now.thread, &marked, &unread),
        gmail(&["gm2"]),
        "and only that one goes to Gmail"
    );
    assert_eq!(marked.snooze_after, Some(Millis(500)), "snooze is kept");
}

#[test]
fn done_changes_every_message_and_gmail_gets_the_ones_outside_trash() {
    let now = inbox_thread_with_a_trashed_message();
    let done = Intent::Done.edit();
    let archived = done.on(&now);
    let changed: Vec<MessageId> = archived.messages.iter().map(|m| m.message).collect();
    assert_eq!(changed, vec![MessageId(1), MessageId(2)], "both in inbox");
    assert_eq!(archived.snooze_after, None, "done clears the snooze");
    assert!(archived.restores_snooze(), "undo knows the snooze changed");
    assert_eq!(
        sent_to_gmail(&now.thread, &archived, &done),
        gmail(&["gm1", "gm2"]),
    );

    let back = Intent::ReturnToInbox.edit();
    assert_eq!(
        sent_to_gmail(&now.thread, &back.on(&now), &back),
        gmail(&["gm1", "gm2", "gm3"]),
        "leaving trash sends the trashed message too"
    );
}

#[test]
fn undo_restores_a_label_an_edit_removed() {
    let now = inbox_thread_with_a_trashed_message();
    let mut archived = Intent::Done.edit().on(&now);
    let first = archived.messages.remove(0);
    let before = &now.thread.messages()[0].labels;
    let after = first.apply(before);
    assert!(!after.has(SystemLabel::Inbox), "INBOX removed");
    let reverted = first
        .reverted(&after)
        .expect("revert restores removed label");
    assert!(
        reverted.apply(&after).has(SystemLabel::Inbox),
        "INBOX restored on undo"
    );
}

#[test]
fn a_wake_returns_messages_outside_trash_to_the_inbox_and_clears_the_snooze() {
    let inbox = SystemLabel::Inbox.label_id();
    let trash = SystemLabel::Trash.label_id();
    let now = ThreadState {
        id: ThreadId(7),
        thread: Thread::new(vec![
            msg(1, 100, "a@x.test", &[]),
            msg(2, 200, "b@x.test", std::slice::from_ref(&inbox)),
            msg(3, 300, "c@x.test", std::slice::from_ref(&trash)),
        ]),
        snoozed_until: Some(Millis(500)),
    };
    let wake = waking();
    let woken = wake.on(&now);
    let changed: Vec<MessageId> = woken.messages.iter().map(|m| m.message).collect();
    assert_eq!(
        changed,
        vec![MessageId(1)],
        "the one live message not there"
    );
    assert_eq!(woken.messages[0].added, vec![inbox], "gains INBOX");
    assert_eq!(woken.snooze_after, None, "the snooze is over");
    assert_eq!(
        sent_to_gmail(&now.thread, &woken, &wake),
        gmail(&["gm1"]),
        "Gmail hears only about the message that changed"
    );
}

#[test]
fn undo_tells_gmail_once_for_each_distinct_label_change() {
    let star = SystemLabel::Starred.label_id();
    let inbox = SystemLabel::Inbox.label_id();
    let message = |id: i64, added: &[LabelId], removed: &[LabelId]| MessageChange {
        message: MessageId(id),
        gmail_id: GmailMessageId(format!("gm{id}")),
        added: added.to_vec(),
        removed: removed.to_vec(),
    };
    let back = ThreadChange {
        thread: ThreadId(7),
        messages: vec![
            message(1, std::slice::from_ref(&inbox), &[]),
            message(2, &[], std::slice::from_ref(&star)),
            message(3, std::slice::from_ref(&inbox), &[]),
        ],
        snooze_before: None,
        snooze_after: None,
    };
    let groups: Vec<(Vec<LabelId>, Vec<LabelId>, Vec<GmailMessageId>)> = back
        .by_label_change()
        .into_iter()
        .map(|((add, remove), messages)| (add.to_vec(), remove.to_vec(), messages))
        .collect();
    assert_eq!(
        groups,
        vec![
            (Vec::new(), vec![star], gmail(&["gm2"])),
            (vec![inbox], Vec::new(), gmail(&["gm1", "gm3"])),
        ]
    );
}
