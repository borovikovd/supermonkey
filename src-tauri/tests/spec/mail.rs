use supermonkey_lib::spec::mail::Thread;
use supermonkey_lib::spec::vocabulary::{
    Addr, Identity, LabelId, MessageId, ReplyTarget, SendAsAddress, SystemLabel, View, addressing,
};

use crate::msg;

#[test]
fn thread_latest_digest_and_views_follow_message_labels() {
    let mut draft = msg(3, 300, "me@acme.test", &[SystemLabel::Draft.label_id()]);
    draft.is_draft = true;
    let live = msg(
        1,
        100,
        "alice@x.test",
        &[
            SystemLabel::Inbox.label_id(),
            SystemLabel::Unread.label_id(),
            LabelId("L_WORK".to_owned()),
        ],
    );
    let trashed = msg(2, 200, "bob@x.test", &[SystemLabel::Trash.label_id()]);
    let thread = Thread::new(vec![draft, trashed, live]);

    let digest = thread.digest().expect("thread has a digest");
    assert_eq!(digest.latest.id, MessageId(1), "live beats trashed/draft");
    assert_eq!(digest.message_count, 1, "counts only live messages");
    assert!(digest.unread, "live unread propagates");
    assert!(View::Inbox.lists(&digest, false), "listed in Inbox");
    assert!(!View::Done.lists(&digest, false), "Inbox thread not Done");
    assert!(
        View::Trash.lists(&digest, false),
        "trashed msg puts in Trash"
    );
    assert!(
        View::AllMail.lists(&digest, false),
        "live thread in AllMail"
    );
    assert!(
        View::Label {
            label: LabelId("L_WORK".to_owned())
        }
        .lists(&digest, false),
        "custom label matches"
    );
    assert!(
        !View::Drafts.lists(&digest, false),
        "Drafts view lists drafts only"
    );
}

#[test]
fn latest_from_someone_else_and_reply_addressing_respect_identity() {
    let identity = Identity::new(
        "me@acme.test",
        "Me",
        vec![SendAsAddress {
            email: "alias@acme.test".to_owned(),
            display_name: "Alias".to_owned(),
            primary: false,
        }],
    );
    let mut from_bob = msg(1, 100, "bob@x.test", &[SystemLabel::Inbox.label_id()]);
    from_bob.to = vec![Addr::new("alias@acme.test"), Addr::new("carol@x.test")];
    from_bob.cc = vec![Addr::new("dave@x.test"), Addr::new("me@acme.test")];
    let from_me = msg(2, 200, "me@acme.test", &[SystemLabel::Sent.label_id()]);
    let thread = Thread::new(vec![from_bob.clone(), from_me]);

    assert_eq!(
        thread.latest_from_someone_else(&identity).map(|m| m.id),
        Some(MessageId(1)),
        "skips own newer reply"
    );

    let reply_all = addressing(
        ReplyTarget {
            from: &from_bob.from,
            to: &from_bob.to,
            cc: &from_bob.cc,
            reply_to: &from_bob.reply_to,
        },
        &identity,
        true,
    );
    assert_eq!(
        reply_all.from.email, "alias@acme.test",
        "picks matching alias"
    );
    assert_eq!(
        reply_all.to,
        vec![Addr::new("bob@x.test")],
        "replies to sender"
    );
    assert_eq!(
        reply_all.cc,
        vec![Addr::new("carol@x.test"), Addr::new("dave@x.test")],
        "reply-all excludes own addresses"
    );
}
