use std::collections::HashMap;
use std::convert::Infallible;

use crate::app::effects::{MailView, MessageLabels, ThreadMeta};
use crate::app::model::{
    AccountId, Addr, DraftId, DraftKind, DraftLifecycle, DraftRecord, GmailMessageId, Identity,
    LabelId, LabelSet, MessageFacts, MessageId, Millis, OutboxId, OutboxItem, Rev, SplitId, Thread,
    ThreadId, UndoAction, UndoEntryId,
};

#[derive(Debug, Default)]
pub(crate) struct FakeMail {
    pub(crate) accounts: Vec<(AccountId, String)>,
    pub(crate) threads: HashMap<ThreadId, (ThreadMeta, Vec<MessageFacts>)>,
    pub(crate) due: Vec<(AccountId, ThreadId)>,
    pub(crate) undo: HashMap<(AccountId, UndoEntryId), UndoAction>,
    pub(crate) splits: HashMap<AccountId, Vec<SplitId>>,
    pub(crate) drafts: Vec<DraftRecord>,
    pub(crate) outbox: Vec<OutboxItem>,
    pub(crate) files: HashMap<AccountId, Vec<String>>,
    pub(crate) row_senders: HashMap<ThreadId, String>,
}

pub(crate) const ANA: AccountId = AccountId(1);
pub(crate) const BEN: AccountId = AccountId(2);

impl FakeMail {
    pub(crate) fn with_accounts() -> Self {
        Self {
            accounts: vec![
                (ANA, "ana@acme.test".to_owned()),
                (BEN, "ben@kite.test".to_owned()),
            ],
            ..Self::default()
        }
    }

    pub(crate) fn thread(
        mut self,
        account: AccountId,
        id: i64,
        snooze_until: Option<Millis>,
        messages: Vec<MessageFacts>,
    ) -> Self {
        self.threads.insert(
            ThreadId(id),
            (
                ThreadMeta {
                    account,
                    snooze_until,
                },
                messages,
            ),
        );
        self
    }
}

pub(crate) fn label(id: &str) -> LabelId {
    LabelId(id.to_owned())
}

pub(crate) fn labels(ids: &[&str]) -> LabelSet {
    ids.iter().map(|id| label(id)).collect()
}

pub(crate) fn draft(id: &str, account: AccountId) -> DraftRecord {
    DraftRecord {
        id: DraftId(id.to_owned()),
        account,
        kind: DraftKind::New,
        reply_all: false,
        thread: None,
        target: None,
        started_on_latest: false,
        from: None,
        to: vec![Addr::new("kim@kite.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Hello".to_owned(),
        body_html: "<p>Hi</p>".to_owned(),
        snippet: "Hi".to_owned(),
        quote_html: None,
        attachments: Vec::new(),
        in_reply_to: None,
        references: Vec::new(),
        updated_at: Millis(0),
        lifecycle: DraftLifecycle::kept(),
        rev: Rev(1),
        in_outbox: false,
    }
}

pub(crate) fn gmail(id: i64) -> GmailMessageId {
    GmailMessageId(format!("g{id}"))
}

pub(crate) fn message(id: i64, labels: &[&str]) -> MessageFacts {
    MessageFacts {
        id: MessageId(id),
        gmail_id: gmail(id),
        date: Millis(id),
        from: Addr::new("kim@kite.test"),
        to: vec![Addr::new("ana@acme.test")],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: "Hello".to_owned(),
        snippet: String::new(),
        message_id_hdr: None,
        in_reply_to: None,
        references: Vec::new(),
        is_list: false,
        is_draft: labels.contains(&"DRAFT"),
        has_attachments: false,
        labels: self::labels(labels),
    }
}

impl MailView for FakeMail {
    type Error = Infallible;

    fn account_exists(&self, account: AccountId) -> Result<bool, Infallible> {
        Ok(self.accounts.iter().any(|(id, _)| *id == account))
    }

    fn account_email(&self, account: AccountId) -> Result<Option<String>, Infallible> {
        Ok(self
            .accounts
            .iter()
            .find(|(id, _)| *id == account)
            .map(|(_, email)| email.clone()))
    }

    fn account_ids(&self) -> Result<Vec<AccountId>, Infallible> {
        Ok(self.accounts.iter().map(|(id, _)| *id).collect())
    }

    fn identity(&self, account: AccountId) -> Result<Option<Identity>, Infallible> {
        Ok(self
            .accounts
            .iter()
            .find(|(id, _)| *id == account)
            .map(|(_, email)| Identity::new(email.clone(), String::new(), Vec::new())))
    }

    fn thread_meta(&self, thread: ThreadId) -> Result<Option<ThreadMeta>, Infallible> {
        Ok(self.threads.get(&thread).map(|(meta, _)| *meta))
    }

    fn thread_sender_email(&self, thread: ThreadId) -> Result<Option<String>, Infallible> {
        Ok(self.row_senders.get(&thread).cloned())
    }

    fn thread(&self, thread: ThreadId) -> Result<Thread, Infallible> {
        Ok(Thread::new(
            self.threads
                .get(&thread)
                .map(|(_, messages)| messages.clone())
                .unwrap_or_default(),
        ))
    }

    fn message_by_gmail(
        &self,
        account: AccountId,
        gmail_id: &GmailMessageId,
    ) -> Result<Option<MessageLabels>, Infallible> {
        Ok(self.threads.iter().find_map(|(thread, (meta, messages))| {
            messages
                .iter()
                .find(|msg| meta.account == account && msg.gmail_id == *gmail_id)
                .map(|msg| MessageLabels {
                    id: msg.id,
                    thread: *thread,
                    labels: msg.labels.clone(),
                })
        }))
    }

    fn due_snoozes(&self, _now: Millis) -> Result<Vec<(AccountId, ThreadId)>, Infallible> {
        Ok(self.due.clone())
    }

    fn undo_entry(
        &self,
        account: AccountId,
        entry: UndoEntryId,
    ) -> Result<Option<UndoAction>, Infallible> {
        Ok(self.undo.get(&(account, entry)).cloned())
    }

    fn split_ids(&self, account: AccountId) -> Result<Vec<SplitId>, Infallible> {
        Ok(self.splits.get(&account).cloned().unwrap_or_default())
    }

    fn draft(&self, id: &DraftId) -> Result<Option<DraftRecord>, Infallible> {
        Ok(self.drafts.iter().find(|d| d.id == *id).cloned())
    }

    fn drafts_for_account(&self, account: AccountId) -> Result<Vec<DraftRecord>, Infallible> {
        Ok(self
            .drafts
            .iter()
            .filter(|d| d.account == account)
            .cloned()
            .collect())
    }

    fn outbox(&self, id: OutboxId) -> Result<Option<OutboxItem>, Infallible> {
        Ok(self.outbox.iter().find(|o| o.id == id).cloned())
    }

    fn outbox_draft_ids(&self, account: AccountId) -> Result<Vec<DraftId>, Infallible> {
        Ok(self
            .outbox
            .iter()
            .filter(|o| o.account == account)
            .map(|o| o.draft.clone())
            .collect())
    }

    fn outbox_all(&self) -> Result<Vec<OutboxItem>, Infallible> {
        Ok(self.outbox.clone())
    }

    fn attachment_files(&self, account: AccountId) -> Result<Vec<String>, Infallible> {
        Ok(self.files.get(&account).cloned().unwrap_or_default())
    }

    fn is_blank_html(&self, html: &str) -> bool {
        html.trim().is_empty()
    }
}
