use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rusqlite::{Row, params};

use crate::model::{
    AccountId, Addr, AttachmentId, DraftId, GmailAttachmentId, GmailMessageId, GmailThreadId,
    HistoryId, LabelId, LabelSet, MessageFacts, MessageId, Millis, Rev, Router, SplitId,
    SystemLabel, Thread, ThreadId, View,
};

use super::sql::{id_list, json_col, to_json};
use super::tx::CachedRouting;
use super::{Db, StoreError, Table, WriteTx};

macro_rules! thread_row_cols {
    () => {
        "t.id, t.account_id, t.gmail_id, t.subject, t.snippet, t.sender, t.sender_email, t.sort_time, t.message_count, t.unread, t.has_attachments, t.has_live, t.in_inbox, t.snooze_until, t.split_id, t.history_id, t.rev"
    };
}

macro_rules! msg_cols {
    () => {
        "id, account_id, thread_id, gmail_id, internal_date, from_name, from_email, to_addrs, cc_addrs, bcc_addrs, reply_to, subject, snippet, message_id_hdr, in_reply_to, references_hdr, is_list, is_draft, is_live, sm_draft_id, label_ids, has_attachments, has_body, rev"
    };
}

macro_rules! att_cols {
    () => {
        "id, message_id, part_id, filename, mime_type, size, gmail_att_id, content_id, is_inline, local_path"
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors independent boolean columns in the threads table"
)]
pub struct ThreadRow {
    pub id: ThreadId,
    pub account: AccountId,
    pub gmail_id: GmailThreadId,
    pub subject: String,
    pub snippet: String,
    pub sender: String,
    pub sender_email: String,
    pub sort_time: Millis,
    pub message_count: u32,
    pub unread: bool,
    pub has_attachments: bool,
    pub has_live: bool,
    pub in_inbox: bool,
    pub snooze_until: Option<Millis>,
    pub split: Option<SplitId>,
    pub history_id: Option<HistoryId>,
    pub rev: Rev,
    pub labels: Vec<LabelId>,
}

impl ThreadRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            account: row.get(1)?,
            gmail_id: row.get(2)?,
            subject: row.get(3)?,
            snippet: row.get(4)?,
            sender: row.get(5)?,
            sender_email: row.get(6)?,
            sort_time: row.get(7)?,
            message_count: u32::try_from(row.get::<_, i64>(8)?.max(0)).unwrap_or(u32::MAX),
            unread: row.get(9)?,
            has_attachments: row.get(10)?,
            has_live: row.get(11)?,
            in_inbox: row.get(12)?,
            snooze_until: row.get(13)?,
            split: row.get(14)?,
            history_id: row.get(15)?,
            rev: row.get(16)?,
            labels: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSyncState {
    pub id: ThreadId,
    pub gmail_id: GmailThreadId,
    pub history_id: Option<HistoryId>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRecord {
    pub id: AttachmentId,
    pub message: MessageId,
    pub part_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub gmail_att_id: Option<GmailAttachmentId>,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub local_path: Option<String>,
}

impl AttachmentRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Self::from_row_at(row, 0)
    }

    fn from_row_at(row: &Row<'_>, off: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(off)?,
            message: row.get(off + 1)?,
            part_id: row.get(off + 2)?,
            filename: row.get(off + 3)?,
            mime_type: row.get(off + 4)?,
            size: row.get(off + 5)?,
            gmail_att_id: row.get(off + 6)?,
            content_id: row.get(off + 7)?,
            is_inline: row.get(off + 8)?,
            local_path: row.get(off + 9)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAttachment {
    pub part_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub gmail_att_id: Option<GmailAttachmentId>,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub local_path: Option<String>,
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
pub struct ConversationView {
    pub thread: ThreadRow,
    pub messages: Vec<(MessageRecord, Vec<AttachmentRecord>)>,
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

impl Db<'_> {
    pub fn thread_row(self, id: ThreadId) -> Result<Option<ThreadRow>, StoreError> {
        let Some(mut row) = self.optional(
            concat!(
                "SELECT ",
                thread_row_cols!(),
                " FROM threads t WHERE t.id = ?1"
            ),
            [id],
            "read thread row",
            ThreadRow::from_row,
        )?
        else {
            return Ok(None);
        };
        row.labels = self.thread_labels_for(id)?;
        Ok(Some(row))
    }

    pub fn thread_account(self, id: ThreadId) -> Result<Option<AccountId>, StoreError> {
        self.optional(
            "SELECT account_id FROM threads WHERE id = ?1",
            [id],
            "read thread account",
            |r| r.get(0),
        )
    }

    pub fn thread_account_and_snooze(
        self,
        id: ThreadId,
    ) -> Result<Option<(AccountId, Option<Millis>)>, StoreError> {
        self.optional(
            "SELECT account_id, snooze_until FROM threads WHERE id = ?1",
            [id],
            "read thread account and snooze",
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn thread_rows(self, ids: &[ThreadId]) -> Result<Vec<ThreadRow>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids_json = id_list(ids)?;
        let mut rows = self.all(
            concat!(
                "SELECT ",
                thread_row_cols!(),
                " FROM threads t WHERE t.id IN (SELECT value FROM json_each(?1))"
            ),
            [&ids_json],
            "read thread rows",
            ThreadRow::from_row,
        )?;
        self.attach_thread_labels(&mut rows, &ids_json)?;
        Ok(rows)
    }

    pub fn thread_by_gmail(
        self,
        account: AccountId,
        gmail_id: &GmailThreadId,
    ) -> Result<Option<ThreadId>, StoreError> {
        self.optional(
            "SELECT id FROM threads WHERE account_id = ?1 AND gmail_id = ?2",
            params![account, gmail_id],
            "find thread by gmail id",
            |r| r.get(0),
        )
    }

    pub fn thread_gmail_id(
        self,
        id: ThreadId,
    ) -> Result<Option<(AccountId, GmailThreadId)>, StoreError> {
        self.optional(
            "SELECT account_id, gmail_id FROM threads WHERE id = ?1",
            [id],
            "read thread gmail id",
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn view_threads(
        self,
        account: AccountId,
        view: &View,
    ) -> Result<Vec<(ThreadId, Option<SplitId>)>, StoreError> {
        match view {
            View::Inbox => self.all(
                "SELECT t.id, t.split_id FROM threads t
                 LEFT JOIN splits s ON s.id = t.split_id
                 WHERE t.account_id = ?1 AND t.in_inbox = 1
                 ORDER BY COALESCE(s.position, 20000), t.sort_time DESC, t.id DESC",
                [account],
                "list inbox threads",
                |r| Ok((r.get(0)?, r.get(1)?)),
            ),
            View::Done => self.all(
                "SELECT id, NULL FROM threads WHERE account_id = ?1 AND has_live = 1 AND in_inbox = 0 AND snooze_until IS NULL ORDER BY sort_time DESC, id DESC",
                [account],
                "list done threads",
                |r| Ok((r.get(0)?, r.get(1)?)),
            ),
            View::AllMail => self.all(
                "SELECT id, NULL FROM threads WHERE account_id = ?1 AND has_live = 1 ORDER BY sort_time DESC, id DESC",
                [account],
                "list all mail threads",
                |r| Ok((r.get(0)?, r.get(1)?)),
            ),
            View::Snoozed => self.all(
                "SELECT id, NULL FROM threads WHERE account_id = ?1 AND has_live = 1 AND in_inbox = 0 AND snooze_until IS NOT NULL ORDER BY snooze_until ASC, id DESC",
                [account],
                "list snoozed threads",
                |r| Ok((r.get(0)?, r.get(1)?)),
            ),
            View::Starred => self.threads_with_label(account, SystemLabel::Starred.id(), true),
            View::Sent => self.threads_with_label(account, SystemLabel::Sent.id(), true),
            View::Trash => self.threads_with_label(account, SystemLabel::Trash.id(), false),
            View::Spam => self.threads_with_label(account, SystemLabel::Spam.id(), false),
            View::Label { label } => self.threads_with_label(account, label.as_str(), true),
            View::Drafts => Ok(Vec::new()),
        }
    }

    fn threads_with_label(
        self,
        account: AccountId,
        label: &str,
        live_only: bool,
    ) -> Result<Vec<(ThreadId, Option<SplitId>)>, StoreError> {
        self.all(
            "SELECT t.id, NULL FROM threads t
             JOIN thread_labels tl ON tl.thread_id = t.id
             WHERE tl.account_id = ?1 AND tl.label_id = ?2 AND (NOT ?3 OR t.has_live = 1)
             ORDER BY t.sort_time DESC, t.id DESC",
            params![account, label, live_only],
            "list label threads",
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn conversation(
        self,
        id: ThreadId,
        trash_mode: bool,
    ) -> Result<Option<ConversationView>, StoreError> {
        let Some(thread) = self.thread_row(id)? else {
            return Ok(None);
        };
        let msgs = self.all(
            concat!(
                "SELECT ",
                msg_cols!(),
                " FROM messages WHERE thread_id = ?1 AND CASE WHEN ?2 THEN is_draft = 0 ELSE is_live = 1 END ORDER BY internal_date, id"
            ),
            params![id, trash_mode],
            "read conversation messages",
            MessageRecord::from_row,
        )?;
        let mut att_map = self.attachments_for_messages(&msgs)?;
        let messages = msgs
            .into_iter()
            .map(|m| {
                let atts = att_map.remove(&m.id).unwrap_or_default();
                (m, atts)
            })
            .collect();
        Ok(Some(ConversationView { thread, messages }))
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

    pub fn thread_facts(self, id: ThreadId) -> Result<Thread, StoreError> {
        let facts = self.load_message_facts(id)?;
        Ok(Thread::new(facts))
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

    pub fn attachment(
        self,
        id: AttachmentId,
    ) -> Result<Option<(AccountId, GmailMessageId, AttachmentRecord)>, StoreError> {
        const SQL: &str = "SELECT m.account_id, m.gmail_id, a.id, a.message_id, a.part_id, a.filename, a.mime_type, a.size, a.gmail_att_id, a.content_id, a.is_inline, a.local_path
             FROM attachments a JOIN messages m ON m.id = a.message_id WHERE a.id = ?1";
        self.optional(SQL, [id], "read attachment", |r| {
            Ok((r.get(0)?, r.get(1)?, AttachmentRecord::from_row_at(r, 2)?))
        })
    }

    pub fn attachments_for_message(
        self,
        id: MessageId,
    ) -> Result<Vec<AttachmentRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                att_cols!(),
                " FROM attachments WHERE message_id = ?1 ORDER BY id"
            ),
            [id],
            "read message attachments",
            AttachmentRecord::from_row,
        )
    }

    pub fn attachment_files(self, account: AccountId) -> Result<Vec<String>, StoreError> {
        self.all(
            "SELECT a.local_path FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.account_id = ?1 AND a.local_path IS NOT NULL",
            [account],
            "list account attachment files",
            |r| r.get(0),
        )
    }

    pub fn all_live_attachment_paths(self) -> Result<HashSet<String>, StoreError> {
        let mut live = HashSet::new();
        self.visit(
            "SELECT local_path FROM attachments WHERE local_path IS NOT NULL",
            [],
            "list all live attachment paths",
            |r| {
                live.insert(r.get::<_, String>(0)?);
                Ok(())
            },
        )?;
        self.visit(
            "SELECT attachments FROM drafts",
            [],
            "list draft attachment paths",
            |r| {
                let list: Vec<super::DraftAttachmentItem> = json_col(r, 0)?;
                for att in list {
                    if let Some(path) = att.path {
                        live.insert(path);
                    }
                }
                Ok(())
            },
        )?;
        Ok(live)
    }

    pub fn sender_inbox_threads(
        self,
        account: AccountId,
        email: &str,
    ) -> Result<Vec<ThreadId>, StoreError> {
        self.all(
            "SELECT id FROM threads WHERE account_id = ?1 AND in_inbox = 1 AND lower(sender_email) = lower(?2) ORDER BY sort_time DESC",
            params![account, email],
            "list sender inbox threads",
            |r| r.get(0),
        )
    }

    pub fn due_snoozes(
        self,
        now: Millis,
    ) -> Result<Vec<(AccountId, ThreadId, Millis)>, StoreError> {
        self.all(
            "SELECT account_id, id, snooze_until FROM threads WHERE snooze_until IS NOT NULL AND snooze_until <= ?1",
            [now],
            "find due snoozes",
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    }

    pub fn next_snooze(self) -> Result<Option<Millis>, StoreError> {
        self.optional(
            "SELECT MIN(snooze_until) FROM threads WHERE snooze_until IS NOT NULL",
            [],
            "find next snooze",
            |r| r.get::<_, Option<Millis>>(0),
        )
        .map(Option::flatten)
    }

    pub fn thread_sync_states(
        self,
        account: AccountId,
    ) -> Result<Vec<ThreadSyncState>, StoreError> {
        self.all(
            "SELECT id, gmail_id, history_id FROM threads WHERE account_id = ?1",
            [account],
            "read thread sync states",
            |r| {
                Ok(ThreadSyncState {
                    id: r.get(0)?,
                    gmail_id: r.get(1)?,
                    history_id: r.get(2)?,
                })
            },
        )
    }

    pub fn owed_threads(self, account: AccountId) -> Result<Vec<GmailThreadId>, StoreError> {
        self.all(
            "SELECT gmail_id FROM threads WHERE account_id = ?1 AND history_id IS NULL ORDER BY sort_time DESC",
            [account],
            "list owed threads",
            |r| r.get(0),
        )
    }

    pub fn threads_needing_bodies(self, ids: &[ThreadId]) -> Result<HashSet<ThreadId>, StoreError> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let encoded = id_list(ids)?;
        let mut out = HashSet::new();
        self.visit(
            "SELECT DISTINCT thread_id FROM messages WHERE is_draft = 0 AND has_body = 0 AND thread_id IN (SELECT value FROM json_each(?1))",
            [encoded],
            "find threads needing bodies",
            |r| {
                out.insert(r.get::<_, ThreadId>(0)?);
                Ok(())
            },
        )?;
        Ok(out)
    }

    fn load_message_facts(self, tid: ThreadId) -> Result<Vec<MessageFacts>, StoreError> {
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

    fn thread_labels_for(self, id: ThreadId) -> Result<Vec<LabelId>, StoreError> {
        self.all(
            "SELECT label_id FROM thread_labels WHERE thread_id = ?1 ORDER BY label_id",
            [id],
            "read thread labels",
            |r| r.get(0),
        )
    }

    fn attach_thread_labels(
        self,
        rows: &mut [ThreadRow],
        ids_json: &str,
    ) -> Result<(), StoreError> {
        let mut grouped: HashMap<ThreadId, Vec<LabelId>> = HashMap::new();
        self.visit(
            "SELECT thread_id, label_id FROM thread_labels WHERE thread_id IN (SELECT value FROM json_each(?1)) ORDER BY label_id",
            [ids_json],
            "batch read thread labels",
            |r| {
                grouped
                    .entry(r.get::<_, ThreadId>(0)?)
                    .or_default()
                    .push(r.get::<_, LabelId>(1)?);
                Ok(())
            },
        )?;
        for row in rows {
            if let Some(labels) = grouped.remove(&row.id) {
                row.labels = labels;
            }
        }
        Ok(())
    }

    fn attachments_for_messages(
        self,
        msgs: &[MessageRecord],
    ) -> Result<HashMap<MessageId, Vec<AttachmentRecord>>, StoreError> {
        if msgs.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<MessageId> = msgs.iter().map(|m| m.id).collect();
        let encoded = id_list(&ids)?;
        let mut grouped: HashMap<MessageId, Vec<AttachmentRecord>> = HashMap::new();
        self.visit(
            concat!(
                "SELECT ",
                att_cols!(),
                " FROM attachments WHERE message_id IN (SELECT value FROM json_each(?1)) ORDER BY id"
            ),
            [encoded],
            "batch read attachments",
            |r| {
                let att = AttachmentRecord::from_row(r)?;
                grouped.entry(att.message).or_default().push(att);
                Ok(())
            },
        )?;
        Ok(grouped)
    }
}

impl WriteTx<'_> {
    pub fn place_thread(
        &mut self,
        account: AccountId,
        gmail_id: &GmailThreadId,
        history_id: Option<HistoryId>,
    ) -> Result<ThreadId, StoreError> {
        let rev = self.stamp();
        let id = self.read().one(
            "INSERT INTO threads (account_id, gmail_id, history_id, rev) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, gmail_id) DO UPDATE SET history_id = COALESCE(excluded.history_id, threads.history_id)
             RETURNING id",
            params![account, gmail_id, history_id, rev],
            "place thread",
            |r| r.get::<_, ThreadId>(0),
        )?;
        Ok(id)
    }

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

    fn replace_attachments(
        &mut self,
        msg_id: MessageId,
        attachments: &[NewAttachment],
    ) -> Result<(), StoreError> {
        let mut existing: HashMap<String, Option<String>> = HashMap::new();
        self.read().visit(
            "SELECT part_id, local_path FROM attachments WHERE message_id = ?1",
            [msg_id],
            "list existing attachment paths",
            |r| {
                existing.insert(r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?);
                Ok(())
            },
        )?;
        if !existing.is_empty() {
            let keep: HashSet<&str> = attachments.iter().map(|a| a.part_id.as_str()).collect();
            let mut removed_paths = Vec::new();
            for (old_part, old_path) in &mut existing {
                if !keep.contains(old_part.as_str()) {
                    self.read().execute(
                        "DELETE FROM attachments WHERE message_id = ?1 AND part_id = ?2",
                        params![msg_id, old_part],
                        "delete removed attachment",
                    )?;
                    if let Some(path) = old_path.take() {
                        removed_paths.push(path);
                    }
                }
            }
            if !removed_paths.is_empty() {
                self.record().removed_attachment_files.extend(removed_paths);
            }
        }
        for att in attachments {
            let local_path = att
                .local_path
                .as_deref()
                .or_else(|| existing.get(&att.part_id).and_then(Option::as_deref));
            self.read().execute(
                "INSERT INTO attachments (message_id, part_id, filename, mime_type, size, gmail_att_id, content_id, is_inline, local_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(message_id, part_id) DO UPDATE SET filename = excluded.filename, mime_type = excluded.mime_type, size = excluded.size, gmail_att_id = excluded.gmail_att_id, content_id = excluded.content_id, is_inline = excluded.is_inline, local_path = COALESCE(excluded.local_path, attachments.local_path)",
                params![
                    msg_id,
                    att.part_id,
                    att.filename,
                    att.mime_type,
                    att.size,
                    att.gmail_att_id,
                    att.content_id,
                    att.is_inline,
                    local_path,
                ],
                "upsert attachment",
            )?;
        }
        Ok(())
    }

    pub fn set_attachment_path(
        &mut self,
        attachment: AttachmentId,
        path: &str,
    ) -> Result<(), StoreError> {
        let Some((account, _, rec)) = self.read().attachment(attachment)? else {
            return Ok(());
        };
        self.read().execute(
            "UPDATE attachments SET local_path = ?2 WHERE id = ?1",
            params![attachment, path],
            "set attachment local path",
        )?;
        self.touch(Some(account), Table::Attachments);
        if let Some(msg) = self.read().message(rec.message)? {
            self.derive_thread(msg.thread)?;
        }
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

    pub fn delete_thread(&mut self, id: ThreadId) -> Result<(), StoreError> {
        let Some(account) = self.read().thread_account(id)? else {
            return Ok(());
        };
        let rev = self.stamp();
        let att_paths: Vec<String> = self.read().all(
            "SELECT a.local_path FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.thread_id = ?1 AND a.local_path IS NOT NULL",
            [id],
            "list deleted thread attachment files",
            |r| r.get(0),
        )?;
        let drafts: Vec<DraftId> = self.read().all(
            "SELECT id FROM drafts WHERE thread_id = ?1",
            [id],
            "find thread drafts",
            |r| r.get(0),
        )?;
        self.read().execute(
            "DELETE FROM messages_fts WHERE rowid IN (SELECT id FROM messages WHERE thread_id = ?1)",
            [id],
            "delete thread fts",
        )?;
        self.read()
            .execute("DELETE FROM threads WHERE id = ?1", [id], "delete thread")?;
        if !att_paths.is_empty() {
            self.record().removed_attachment_files.extend(att_paths);
        }
        for did in drafts {
            self.read().execute(
                "UPDATE drafts SET rev = ?2 WHERE id = ?1",
                params![did, rev],
                "stamp draft after thread delete",
            )?;
            self.record().draft(account, did);
        }
        self.record().thread(account, id);
        self.touch(Some(account), Table::Messages);
        Ok(())
    }

    pub fn set_thread_snooze(
        &mut self,
        id: ThreadId,
        snooze_until: Option<Millis>,
    ) -> Result<(), StoreError> {
        let Some((account, current_snooze)) = self.read().thread_account_and_snooze(id)? else {
            return Ok(());
        };
        if current_snooze == snooze_until {
            return Ok(());
        }
        let rev = self.stamp();
        self.read().execute(
            "UPDATE threads SET snooze_until = ?2, rev = ?3 WHERE id = ?1",
            params![id, snooze_until, rev],
            "update thread snooze",
        )?;
        self.record().thread(account, id);
        Ok(())
    }

    pub fn set_thread_history_id(
        &mut self,
        id: ThreadId,
        history_id: HistoryId,
    ) -> Result<(), StoreError> {
        let Some((account, _)) = self.read().thread_gmail_id(id)? else {
            return Ok(());
        };
        let changed = self.read().execute(
            "UPDATE threads SET history_id = ?2 WHERE id = ?1 AND (history_id IS NULL OR history_id != ?2)",
            params![id, history_id],
            "set thread history_id",
        )?;
        if changed > 0 {
            self.touch(Some(account), Table::SyncCursor);
        }
        Ok(())
    }

    pub fn clear_thread_history_ids(
        &mut self,
        account: AccountId,
        ids: &[ThreadId],
    ) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let encoded = id_list(ids)?;
        let changed = self.read().execute(
            "UPDATE threads SET history_id = NULL WHERE account_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
            params![account, encoded],
            "clear thread history ids",
        )?;
        if changed > 0 {
            self.touch(Some(account), Table::SyncCursor);
        }
        Ok(())
    }

    pub fn derive_thread(&mut self, id: ThreadId) -> Result<(), StoreError> {
        let Some(account) = self.read().thread_account(id)? else {
            return Ok(());
        };
        let facts = self.read().load_message_facts(id)?;
        if facts.is_empty() {
            return self.delete_thread(id);
        }
        let thread = Thread::new(facts);
        let Some(digest) = thread.digest() else {
            return self.delete_thread(id);
        };
        let split_id = if digest.in_inbox() {
            self.route_thread(account, &thread, Some(&digest.labels))?
        } else {
            None
        };
        let rev = self.stamp();
        self.read().execute(
            "UPDATE threads SET subject = ?2, snippet = ?3, sender = ?4, sender_email = ?5, sort_time = ?6, message_count = ?7, unread = ?8, has_attachments = ?9, has_live = ?10, in_inbox = ?11, split_id = ?12, rev = ?13 WHERE id = ?1",
            params![
                id,
                digest.subject,
                digest.snippet,
                digest.sender,
                digest.sender_email,
                digest.sort_time,
                i64::from(digest.message_count),
                digest.unread,
                digest.has_attachments,
                digest.has_live,
                digest.in_inbox(),
                split_id,
                rev,
            ],
            "update derived thread",
        )?;
        self.read().execute(
            "DELETE FROM thread_labels WHERE thread_id = ?1",
            [id],
            "clear thread_labels",
        )?;
        for label in &digest.labels {
            self.read().execute(
                "INSERT INTO thread_labels (thread_id, account_id, label_id) VALUES (?1, ?2, ?3)",
                params![id, account, label],
                "insert thread label",
            )?;
        }
        self.record().thread(account, id);
        Ok(())
    }

    pub fn reroute_inbox(&mut self, account: AccountId) -> Result<(), StoreError> {
        let inbox: Vec<(ThreadId, Option<SplitId>)> = self.read().all(
            "SELECT id, split_id FROM threads WHERE account_id = ?1 AND in_inbox = 1",
            [account],
            "list inbox threads for reroute",
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (tid, old_split) in inbox {
            let facts = self.read().load_message_facts(tid)?;
            let thread = Thread::new(facts);
            let new_split = self.route_thread(account, &thread, None)?;
            if new_split != old_split {
                let rev = self.stamp();
                self.read().execute(
                    "UPDATE threads SET split_id = ?2, rev = ?3 WHERE id = ?1",
                    params![tid, new_split, rev],
                    "update thread split",
                )?;
                self.record().thread(account, tid);
            }
        }
        Ok(())
    }

    fn route_thread(
        &mut self,
        account: AccountId,
        thread: &Thread,
        labels: Option<&LabelSet>,
    ) -> Result<Option<SplitId>, StoreError> {
        if !self.routing.contains_key(&account) {
            let db = self.read();
            let Some(acct) = db.account(account)? else {
                return Ok(None);
            };
            let splits = db.splits(account)?;
            let pins = db.pins(account)?;
            let user_labels = db.user_label_names(account)?;
            self.routing.insert(
                account,
                CachedRouting {
                    router: Router::new(splits, pins),
                    identity: acct.into_identity(),
                    user_labels,
                },
            );
        }
        Ok(self.routing.get(&account).and_then(|c| match labels {
            Some(ls) => c
                .router
                .route_with_labels(thread, ls, &c.identity, &c.user_labels),
            None => c.router.route(thread, &c.identity, &c.user_labels),
        }))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MessageBodyWrite<'a> {
    pub html: &'a str,
    pub quote_html: Option<&'a str>,
    pub body_text: &'a str,
    pub attachments: &'a [NewAttachment],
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
