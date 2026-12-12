use std::borrow::Cow;

use rusqlite::{Row, params};

use crate::model::{
    AccountId, Addr, DraftId, GmailMessageId, LabelSet, MessageFacts, MessageId, Millis, Rev,
    SystemLabel, ThreadId,
};

use super::attachments::NewAttachment;
use super::sql::{id_list, json_col, to_json};
use super::{Db, StoreError, Table, WriteTx};

macro_rules! msg_cols {
    () => {
        "id, account_id, thread_id, gmail_id, internal_date, from_name, from_email, to_addrs, cc_addrs, bcc_addrs, reply_to, subject, snippet, message_id_hdr, in_reply_to, references_hdr, is_list, is_draft, is_live, sm_draft_id, label_ids, has_attachments, has_body, rev"
    };
}

macro_rules! message_facts_cols {
    () => {
        "id, gmail_id, internal_date, from_name, from_email, to_addrs, cc_addrs, subject, snippet, message_id_hdr, in_reply_to, references_hdr, is_list, is_draft, has_attachments, label_ids"
    };
}
pub(super) use message_facts_cols;

pub(super) fn message_facts_from_row(r: &Row<'_>) -> rusqlite::Result<MessageFacts> {
    Ok(MessageFacts {
        id: r.get(0)?,
        gmail_id: r.get(1)?,
        date: r.get(2)?,
        from: Addr {
            name: r.get(3)?,
            email: r.get(4)?,
        },
        to: json_col(r, 5)?,
        cc: json_col(r, 6)?,
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: r.get(7)?,
        snippet: r.get(8)?,
        message_id_hdr: r.get(9)?,
        in_reply_to: r.get(10)?,
        references: json_col(r, 11)?,
        is_list: r.get(12)?,
        is_draft: r.get(13)?,
        has_attachments: r.get(14)?,
        labels: json_col(r, 15)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors independent boolean columns in the messages table"
)]
pub struct MessageRecord {
    pub id: MessageId,
    pub account: AccountId,
    pub thread: ThreadId,
    pub gmail_id: GmailMessageId,
    pub date: Millis,
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    pub subject: String,
    pub snippet: String,
    pub message_id_hdr: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub is_list: bool,
    pub is_draft: bool,
    pub is_live: bool,
    pub sm_draft_id: Option<DraftId>,
    pub labels: LabelSet,
    pub has_attachments: bool,
    pub has_body: bool,
    pub rev: Rev,
}

impl MessageRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            account: row.get(1)?,
            thread: row.get(2)?,
            gmail_id: row.get(3)?,
            date: row.get(4)?,
            from: Addr {
                name: row.get(5)?,
                email: row.get(6)?,
            },
            to: json_col(row, 7)?,
            cc: json_col(row, 8)?,
            bcc: json_col(row, 9)?,
            reply_to: json_col(row, 10)?,
            subject: row.get(11)?,
            snippet: row.get(12)?,
            message_id_hdr: row.get(13)?,
            in_reply_to: row.get(14)?,
            references: json_col(row, 15)?,
            is_list: row.get(16)?,
            is_draft: row.get(17)?,
            is_live: row.get(18)?,
            sm_draft_id: row.get(19)?,
            labels: json_col(row, 20)?,
            has_attachments: row.get(21)?,
            has_body: row.get(22)?,
            rev: row.get(23)?,
        })
    }

    #[must_use]
    pub fn into_facts(self) -> MessageFacts {
        MessageFacts {
            id: self.id,
            gmail_id: self.gmail_id,
            date: self.date,
            from: self.from,
            to: self.to,
            cc: self.cc,
            bcc: self.bcc,
            reply_to: self.reply_to,
            subject: self.subject,
            snippet: self.snippet,
            message_id_hdr: self.message_id_hdr,
            in_reply_to: self.in_reply_to,
            references: self.references,
            is_list: self.is_list,
            is_draft: self.is_draft,
            has_attachments: self.has_attachments,
            labels: self.labels,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewMessage {
    pub gmail_id: GmailMessageId,
    pub date: Millis,
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    pub subject: String,
    pub snippet: String,
    pub message_id_hdr: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub is_list: bool,
    pub is_draft: bool,
    pub sm_draft_id: Option<DraftId>,
    pub labels: LabelSet,
    pub has_attachments: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageBodyRecord {
    pub id: MessageId,
    pub html: String,
    pub quote_html: Option<String>,
}

impl MessageBodyRecord {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            html: r.get(1)?,
            quote_html: r.get(2)?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MessageBodyWrite<'a> {
    pub html: &'a str,
    pub quote_html: Option<&'a str>,
    pub body_text: &'a str,
    pub attachments: &'a [NewAttachment],
}

impl Db<'_> {
    pub(super) fn conversation_messages(
        self,
        id: ThreadId,
        trash_mode: bool,
    ) -> Result<Vec<MessageRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                msg_cols!(),
                " FROM messages WHERE thread_id = ?1 AND CASE WHEN ?2 THEN is_draft = 0 ELSE is_live = 1 END ORDER BY internal_date, id"
            ),
            params![id, trash_mode],
            "read conversation messages",
            MessageRecord::from_row,
        )
    }

    pub fn thread_messages(self, id: ThreadId) -> Result<Vec<MessageRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                msg_cols!(),
                " FROM messages WHERE thread_id = ?1 ORDER BY internal_date, id"
            ),
            [id],
            "read thread messages",
            MessageRecord::from_row,
        )
    }

    pub fn message(self, id: MessageId) -> Result<Option<MessageRecord>, StoreError> {
        self.optional(
            concat!("SELECT ", msg_cols!(), " FROM messages WHERE id = ?1"),
            [id],
            "read message",
            MessageRecord::from_row,
        )
    }

    pub fn message_by_gmail(
        self,
        account: AccountId,
        gmail_id: &GmailMessageId,
    ) -> Result<Option<MessageRecord>, StoreError> {
        self.optional(
            concat!(
                "SELECT ",
                msg_cols!(),
                " FROM messages WHERE account_id = ?1 AND gmail_id = ?2"
            ),
            params![account, gmail_id],
            "read message by gmail id",
            MessageRecord::from_row,
        )
    }

    pub fn message_bodies(self, ids: &[MessageId]) -> Result<Vec<MessageBodyRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids_json = id_list(ids)?;
        self.all(
            "SELECT id, COALESCE(body_html, ''), quote_html FROM messages WHERE has_body = 1 AND id IN (SELECT value FROM json_each(?1))",
            [ids_json],
            "read message bodies",
            MessageBodyRecord::from_row,
        )
    }

    pub fn message_body(self, id: MessageId) -> Result<Option<MessageBodyRecord>, StoreError> {
        self.optional(
            "SELECT id, COALESCE(body_html, ''), quote_html FROM messages WHERE id = ?1 AND has_body = 1",
            [id],
            "read message body",
            MessageBodyRecord::from_row,
        )
    }

    pub(super) fn load_message_facts(self, tid: ThreadId) -> Result<Vec<MessageFacts>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                message_facts_cols!(),
                " FROM messages WHERE thread_id = ?1 ORDER BY internal_date, id"
            ),
            [tid],
            "load message facts",
            message_facts_from_row,
        )
    }
}

impl WriteTx<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "single ON CONFLICT upsert binds all 23 message columns and reindexes FTS"
    )]
    pub fn upsert_message(
        &mut self,
        account: AccountId,
        thread: ThreadId,
        msg: &NewMessage,
    ) -> Result<MessageId, StoreError> {
        let rev = self.stamp();
        let is_live = !msg.is_draft
            && !msg.labels.has(SystemLabel::Trash)
            && !msg.labels.has(SystemLabel::Spam);
        let old_thread: Option<ThreadId> = self.read().optional(
            "SELECT thread_id FROM messages WHERE account_id = ?1 AND gmail_id = ?2",
            params![account, msg.gmail_id],
            "lookup message thread",
            |r| r.get(0),
        )?;
        let msg_id: MessageId = self.read().one(
            "INSERT INTO messages (account_id, thread_id, gmail_id, internal_date, from_name, from_email, to_addrs, cc_addrs, bcc_addrs, reply_to, subject, snippet, message_id_hdr, in_reply_to, references_hdr, is_list, is_draft, is_live, sm_draft_id, label_ids, has_attachments, rev)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
             ON CONFLICT(account_id, gmail_id) DO UPDATE SET
               thread_id = excluded.thread_id, internal_date = excluded.internal_date,
               from_name = excluded.from_name, from_email = excluded.from_email,
               to_addrs = excluded.to_addrs, cc_addrs = excluded.cc_addrs,
               bcc_addrs = excluded.bcc_addrs, reply_to = excluded.reply_to,
               subject = excluded.subject, snippet = excluded.snippet,
               message_id_hdr = excluded.message_id_hdr, in_reply_to = excluded.in_reply_to,
               references_hdr = excluded.references_hdr, is_list = excluded.is_list,
               is_draft = excluded.is_draft, is_live = excluded.is_live,
               sm_draft_id = COALESCE(excluded.sm_draft_id, messages.sm_draft_id),
               label_ids = excluded.label_ids,
               has_attachments = COALESCE(?23, messages.has_attachments),
               rev = excluded.rev
             RETURNING id",
            params![
                account,
                thread,
                msg.gmail_id,
                msg.date,
                msg.from.name,
                msg.from.email,
                to_json(&msg.to)?,
                to_json(&msg.cc)?,
                to_json(&msg.bcc)?,
                to_json(&msg.reply_to)?,
                msg.subject,
                msg.snippet,
                msg.message_id_hdr,
                msg.in_reply_to,
                to_json(&msg.references)?,
                msg.is_list,
                msg.is_draft,
                is_live,
                msg.sm_draft_id,
                to_json(&msg.labels)?,
                msg.has_attachments.unwrap_or(false),
                rev,
                msg.has_attachments,
            ],
            "upsert message",
            |r| r.get(0),
        )?;
        if let Some(prev) = old_thread
            && prev != thread
        {
            self.derive_thread(prev)?;
        }
        let existing_body: Option<String> = self
            .read()
            .optional(
                "SELECT body_text FROM messages WHERE id = ?1",
                [msg_id],
                "read existing body_text",
                |r| r.get::<_, Option<String>>(0),
            )?
            .flatten();
        write_fts_row(
            self.read(),
            msg_id,
            &msg.from,
            &msg.to,
            &msg.cc,
            &msg.subject,
            existing_body.as_deref().unwrap_or(&msg.snippet),
        )?;
        self.record().thread(account, thread);
        self.touch(Some(account), Table::Messages);
        Ok(msg_id)
    }

    pub fn store_message_body(
        &mut self,
        msg_id: MessageId,
        body: &MessageBodyWrite<'_>,
    ) -> Result<(), StoreError> {
        let Some(record) = self.read().message(msg_id)? else {
            return Ok(());
        };
        let rev = self.stamp();
        let has_att = body.attachments.iter().any(|a| !a.is_inline);
        self.read().execute(
            "UPDATE messages SET has_body = 1, body_html = ?2, quote_html = ?3, body_text = ?4, has_attachments = ?5, rev = ?6 WHERE id = ?1",
            params![msg_id, body.html, body.quote_html, body.body_text, has_att, rev],
            "store message body",
        )?;
        self.replace_attachments(msg_id, body.attachments)?;
        write_fts_row(
            self.read(),
            msg_id,
            &record.from,
            &record.to,
            &record.cc,
            &record.subject,
            body.body_text,
        )?;
        self.touch(Some(record.account), Table::Messages);
        self.touch(Some(record.account), Table::Attachments);
        self.derive_thread(record.thread)?;
        Ok(())
    }

    pub fn set_message_labels(
        &mut self,
        msg_id: MessageId,
        labels: &LabelSet,
    ) -> Result<Option<ThreadId>, StoreError> {
        let Some((account, thread, is_draft, current_labels)) = self.read().optional(
            "SELECT account_id, thread_id, is_draft, label_ids FROM messages WHERE id = ?1",
            [msg_id],
            "read message labels",
            |r| {
                Ok((
                    r.get::<_, AccountId>(0)?,
                    r.get::<_, ThreadId>(1)?,
                    r.get::<_, bool>(2)?,
                    json_col::<LabelSet>(r, 3)?,
                ))
            },
        )?
        else {
            return Ok(None);
        };
        if current_labels == *labels {
            return Ok(Some(thread));
        }
        let rev = self.stamp();
        let is_live =
            !is_draft && !labels.has(SystemLabel::Trash) && !labels.has(SystemLabel::Spam);
        let encoded = to_json(labels)?;
        self.read().execute(
            "UPDATE messages SET label_ids = ?2, is_live = ?3, rev = ?4 WHERE id = ?1",
            params![msg_id, encoded, is_live, rev],
            "set message labels",
        )?;
        self.record().thread(account, thread);
        self.touch(Some(account), Table::Messages);
        Ok(Some(thread))
    }

    pub fn delete_message(&mut self, msg_id: MessageId) -> Result<Option<ThreadId>, StoreError> {
        let Some((account, thread)) = self.read().optional(
            "SELECT account_id, thread_id FROM messages WHERE id = ?1",
            [msg_id],
            "read message ownership",
            |r| Ok((r.get::<_, AccountId>(0)?, r.get::<_, ThreadId>(1)?)),
        )?
        else {
            return Ok(None);
        };
        let rev = self.stamp();
        let att_paths: Vec<String> = self.read().all(
            "SELECT local_path FROM attachments WHERE message_id = ?1 AND local_path IS NOT NULL",
            [msg_id],
            "list deleted message attachment files",
            |r| r.get(0),
        )?;
        let target_drafts: Vec<DraftId> = self.read().all(
            "SELECT id FROM drafts WHERE target_message_id = ?1",
            [msg_id],
            "find drafts targeting deleted message",
            |r| r.get(0),
        )?;
        self.read().execute(
            "DELETE FROM messages_fts WHERE rowid = ?1",
            [msg_id],
            "delete message fts",
        )?;
        self.read().execute(
            "DELETE FROM messages WHERE id = ?1",
            [msg_id],
            "delete message",
        )?;
        if !att_paths.is_empty() {
            self.record().removed_attachment_files.extend(att_paths);
        }
        for did in target_drafts {
            self.read().execute(
                "UPDATE drafts SET rev = ?2 WHERE id = ?1",
                params![did, rev],
                "stamp unlinked draft",
            )?;
            self.record().draft(account, did);
        }
        self.touch(Some(account), Table::Messages);
        self.derive_thread(thread)?;
        Ok(Some(thread))
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "FTS index row combines message id, addressing, subject, and body text"
)]
fn write_fts_row(
    db: Db<'_>,
    msg_id: MessageId,
    from: &Addr,
    to: &[Addr],
    cc: &[Addr],
    subject: &str,
    body: &str,
) -> Result<(), StoreError> {
    let from_text = format_addr_fts(from);
    let to_text = format_addrs_fts(to);
    let cc_text = format_addrs_fts(cc);
    db.execute(
        "DELETE FROM messages_fts WHERE rowid = ?1",
        [msg_id],
        "delete old fts",
    )?;
    db.execute(
        "INSERT INTO messages_fts (rowid, from_text, to_text, cc_text, subject, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![msg_id, from_text.as_ref(), to_text, cc_text, subject, body],
        "insert fts row",
    )?;
    Ok(())
}

fn format_addr_fts(addr: &Addr) -> Cow<'_, str> {
    match addr.name.as_deref().filter(|n| !n.is_empty()) {
        Some(name) => Cow::Owned(format!("{name} {}", addr.email)),
        None => Cow::Borrowed(&addr.email),
    }
}

fn format_addrs_fts(addrs: &[Addr]) -> String {
    let mut out = String::new();
    for (idx, addr) in addrs.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if let Some(name) = addr.name.as_deref().filter(|n| !n.is_empty()) {
            out.push_str(name);
            out.push(' ');
        }
        out.push_str(&addr.email);
    }
    out
}
