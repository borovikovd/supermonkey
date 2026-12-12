use std::collections::{HashMap, HashSet};

use rusqlite::{Row, params};

use crate::model::{AccountId, AttachmentId, GmailAttachmentId, GmailMessageId, MessageId};

use super::messages::MessageRecord;
use super::sql::{id_list, json_col};
use super::{Db, StoreError, Table, WriteTx};

macro_rules! att_cols {
    () => {
        "id, message_id, part_id, filename, mime_type, size, gmail_att_id, content_id, is_inline, local_path"
    };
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

impl Db<'_> {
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

    pub(super) fn attachments_for_messages(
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
    pub(super) fn replace_attachments(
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
}
