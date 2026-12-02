use supermonkey_lib::spec::mailbox::{Stop, Verdict};
use supermonkey_lib::spec::sending::sendable;
use supermonkey_lib::spec::vocabulary::{
    AccountId, Addr, DraftId, DraftKind, DraftLifecycle, DraftRecord, Millis, Rev,
};

#[expect(
    clippy::panic,
    reason = "fails the test when the verdict is not a refusal"
)]
fn refusal(verdict: Verdict) -> String {
    match verdict {
        Err(Stop::Refused(refusal)) => refusal.into_parts().0,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn sendable_reports_exact_recipient_messages() {
    let mut draft = DraftRecord {
        id: DraftId("d1".to_owned()),
        account: AccountId(1),
        kind: DraftKind::New,
        reply_all: false,
        thread: None,
        target: None,
        started_on_latest: false,
        from: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        body_html: String::new(),
        snippet: String::new(),
        quote_html: None,
        attachments: Vec::new(),
        in_reply_to: None,
        references: Vec::new(),
        updated_at: Millis(0),
        lifecycle: DraftLifecycle::kept(),
        rev: Rev(1),
        in_outbox: false,
    };
    assert_eq!(refusal(sendable(&draft)), "Add a recipient");
    draft.to = vec![Addr::new("not-an-email")];
    assert_eq!(
        refusal(sendable(&draft)),
        "Not sent: not-an-email isn't a valid email address"
    );
    draft.cc = vec![Addr::new("also-bad")];
    assert_eq!(
        refusal(sendable(&draft)),
        "Fix these addresses: not-an-email, also-bad"
    );
}
