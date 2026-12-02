mod mail;
mod outbox;
mod sending;
mod triage;
mod views;

use supermonkey_lib::spec::mail::MessageFacts;
use supermonkey_lib::spec::vocabulary::{Addr, GmailMessageId, LabelId, MessageId, Millis};

#[must_use]
pub fn msg(id: i64, date: i64, from: &str, labels: &[LabelId]) -> MessageFacts {
    MessageFacts {
        id: MessageId(id),
        gmail_id: GmailMessageId(format!("gm{id}")),
        date: Millis(date),
        from: Addr::new(from),
        to: vec![Addr::new("me@acme.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: format!("Subj {id}"),
        snippet: format!("Snip {id}"),
        message_id_hdr: Some(format!("<m{id}@acme.test>")),
        in_reply_to: None,
        references: Vec::new(),
        is_list: false,
        is_draft: false,
        has_attachments: false,
        labels: labels.iter().cloned().collect(),
    }
}
