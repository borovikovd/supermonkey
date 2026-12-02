use supermonkey_lib::spec::mail::Thread;
use supermonkey_lib::spec::triage::{
    LabelDelta, ModifyError, SnoozeEdit, ThreadModify, plan_modify,
};
use supermonkey_lib::spec::vocabulary::{MessageId, Millis, ModifyKind, SystemLabel, ThreadId};

use crate::msg;

#[test]
fn plan_modify_and_revert_handle_unread_isolation_and_undo() {
    assert_eq!(
        LabelDelta::new(
            vec![SystemLabel::Unread.label_id()],
            vec![SystemLabel::Inbox.label_id()],
        ),
        Err(ModifyError::UnreadMixed),
        "UNREAD cannot mix with other label edits"
    );

    let m1 = msg(1, 100, "a@x.test", &[SystemLabel::Inbox.label_id()]);
    let m2 = msg(2, 200, "b@x.test", &[SystemLabel::Inbox.label_id()]);
    let thread = Thread::new(vec![m1.clone(), m2]);

    let unread = LabelDelta::new(vec![SystemLabel::Unread.label_id()], Vec::new()).unwrap();
    let unread_change = plan_modify(
        ThreadModify {
            thread_id: ThreadId(7),
            thread: &thread,
            kind: ModifyKind::Unread,
            snooze_before: None,
            snooze_edit: None,
        },
        &unread,
    );
    assert_eq!(
        unread_change.messages.len(),
        1,
        "mark unread touches latest only"
    );
    assert_eq!(
        unread_change.messages[0].message,
        MessageId(2),
        "targets latest live"
    );

    let done = LabelDelta::new(Vec::new(), vec![SystemLabel::Inbox.label_id()]).unwrap();
    let mut done_change = plan_modify(
        ThreadModify {
            thread_id: ThreadId(7),
            thread: &thread,
            kind: ModifyKind::Done,
            snooze_before: Some(Millis(500)),
            snooze_edit: Some(SnoozeEdit::Clear),
        },
        &done,
    );
    assert_eq!(
        done_change.messages.len(),
        2,
        "archive touches every message"
    );
    assert!(done_change.restores_snooze(), "undo knows snooze changed");
    let mc = done_change.messages.remove(0);
    let after = mc.apply(&m1.labels);
    assert!(!after.has(SystemLabel::Inbox), "INBOX removed");
    let reverted = mc.reverted(&after).expect("revert restores removed label");
    assert!(
        reverted.apply(&after).has(SystemLabel::Inbox),
        "INBOX restored on undo"
    );
}
