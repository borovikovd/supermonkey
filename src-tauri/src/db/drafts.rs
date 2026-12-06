use std::collections::HashSet;

use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};

use crate::model::{
    AccountId, Addr, AttachmentId, DraftContentRef, DraftDefaults, DraftId, DraftKind,
    DraftLifecycle, DraftStage, DraftWait, GmailAttachmentId, GmailDraftId, MessageId, Millis, Rev,
    ThreadId,
};

use super::sql::{id_list, json_col, json_col_opt, to_json};
use super::{Db, StoreError, WriteTx};

macro_rules! draft_cols {
    () => {
        "id, account_id, kind, reply_all, thread_id, target_message_id, started_on_latest, from_addr, to_addrs, cc_addrs, bcc_addrs, subject, body_html, snippet, quote_html, attachments, in_reply_to, references_hdr, updated_at, stage, defaults, waits_for, gmail_draft_id, gmail_message_id, gmail_thread_id, gmail_create_sent, gmail_change_skipped, rev"
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftAttachmentItem {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub path: Option<String>,
    #[serde(default)]
    pub source: Option<AttachmentId>,
    #[serde(default)]
    pub gmail_att_id: Option<GmailAttachmentId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRecord {
    pub id: DraftId,
    pub account: AccountId,
    pub kind: DraftKind,
    pub reply_all: bool,
    pub thread: Option<ThreadId>,
    pub target: Option<MessageId>,
    pub started_on_latest: bool,
    pub from: Option<Addr>,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub subject: String,
    pub body_html: String,
    pub snippet: String,
    pub quote_html: Option<String>,
    pub attachments: Vec<DraftAttachmentItem>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub updated_at: Millis,
    pub lifecycle: DraftLifecycle,
    pub rev: Rev,
    pub in_outbox: bool,
}

impl DraftRecord {
    #[must_use]
    pub fn content_ref(&self) -> DraftContentRef<'_> {
        DraftContentRef {
            from: self.from.as_ref(),
            to: &self.to,
            cc: &self.cc,
            bcc: &self.bcc,
            subject: &self.subject,
            body_html: &self.body_html,
        }
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let stage_str = row.get_ref(19)?.as_str()?;
        let defaults: Option<DraftDefaults> = json_col_opt(row, 20)?;
        let stage = match (stage_str, defaults) {
            ("fresh", Some(d)) => DraftStage::Fresh { defaults: d },
            ("kept", None) => DraftStage::Kept,
            _ => {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    19,
                    rusqlite::types::Type::Text,
                    Box::new(StoreError::Invalid("corrupt draft stage")),
                ));
            }
        };
        let from_raw = row.get_ref(7)?.as_str()?;
        let from = if from_raw.is_empty() || from_raw == "null" {
            None
        } else {
            serde_json::from_str(from_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    7,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?
        };
        Ok(Self {
            id: row.get(0)?,
            account: row.get(1)?,
            kind: row.get(2)?,
            reply_all: row.get(3)?,
            thread: row.get(4)?,
            target: row.get(5)?,
            started_on_latest: row.get(6)?,
            from,
            to: json_col(row, 8)?,
            cc: json_col(row, 9)?,
            bcc: json_col(row, 10)?,
            subject: row.get(11)?,
            body_html: row.get(12)?,
            snippet: row.get(13)?,
            quote_html: row.get(14)?,
            attachments: json_col(row, 15)?,
            in_reply_to: row.get(16)?,
            references: json_col(row, 17)?,
            updated_at: row.get(18)?,
            lifecycle: DraftLifecycle {
                stage,
                waits_for: row.get(21)?,
                gmail_draft_id: row.get(22)?,
                gmail_message_id: row.get(23)?,
                gmail_thread_id: row.get(24)?,
                gmail_create_sent: row.get(25)?,
                gmail_change_skipped: row.get(26)?,
            },
            rev: row.get(27)?,
            in_outbox: row.get(28)?,
        })
    }
}

impl Db<'_> {
    pub fn draft(self, id: &DraftId) -> Result<Option<DraftRecord>, StoreError> {
        self.optional(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", EXISTS(SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) FROM drafts WHERE id = ?1"
            ),
            [id],
            "read draft",
            DraftRecord::from_row,
        )
    }

    pub fn draft_by_gmail(
        self,
        account: AccountId,
        gmail_id: &GmailDraftId,
    ) -> Result<Option<DraftRecord>, StoreError> {
        self.optional(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", EXISTS(SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) FROM drafts WHERE account_id = ?1 AND gmail_draft_id = ?2"
            ),
            params![account, gmail_id],
            "read draft by gmail id",
            DraftRecord::from_row,
        )
    }

    pub fn drafts_for_account(self, account: AccountId) -> Result<Vec<DraftRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", EXISTS(SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) FROM drafts WHERE account_id = ?1 ORDER BY updated_at DESC, id"
            ),
            [account],
            "list account drafts",
            DraftRecord::from_row,
        )
    }

    pub fn drafts_list(self, account: AccountId) -> Result<Vec<DraftRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", 0 FROM drafts WHERE account_id = ?1 AND stage = 'kept' AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) ORDER BY updated_at DESC, id"
            ),
            [account],
            "list visible drafts",
            DraftRecord::from_row,
        )
    }

    pub fn drafts_by_ids(self, ids: &[DraftId]) -> Result<Vec<DraftRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let encoded = id_list(ids)?;
        self.all(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", EXISTS(SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) FROM drafts WHERE id IN (SELECT value FROM json_each(?1))"
            ),
            [encoded],
            "batch read drafts",
            DraftRecord::from_row,
        )
    }

    pub fn drafts_on_thread(self, thread: ThreadId) -> Result<Vec<DraftRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", 0 FROM drafts WHERE thread_id = ?1 AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) ORDER BY updated_at ASC, id"
            ),
            [thread],
            "list thread drafts",
            DraftRecord::from_row,
        )
    }

    pub fn drafts_awaiting_body(self, message: MessageId) -> Result<Vec<DraftRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                draft_cols!(),
                ", EXISTS(SELECT 1 FROM outbox o WHERE o.draft_id = drafts.id) FROM drafts WHERE target_message_id = ?1 AND waits_for = ?2"
            ),
            params![message, DraftWait::TargetBody],
            "list drafts awaiting target body",
            DraftRecord::from_row,
        )
    }

    pub fn all_draft_ids(self) -> Result<HashSet<DraftId>, StoreError> {
        let rows = self.all("SELECT id FROM drafts", [], "list all draft ids", |r| {
            r.get::<_, DraftId>(0)
        })?;
        Ok(rows.into_iter().collect())
    }
}

impl WriteTx<'_> {
    fn draft_thread_id(&self, id: &DraftId) -> Result<Option<ThreadId>, StoreError> {
        Ok(self
            .read()
            .optional(
                "SELECT thread_id FROM drafts WHERE id = ?1",
                [id],
                "read draft thread",
                |r| r.get::<_, Option<ThreadId>>(0),
            )?
            .flatten())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single ON CONFLICT upsert binds all 28 draft columns atomically"
    )]
    pub fn put_draft(&mut self, draft: &DraftRecord) -> Result<Rev, StoreError> {
        let old_thread = self.draft_thread_id(&draft.id)?;
        let rev = self.stamp();
        let (stage_str, defaults_json) = match &draft.lifecycle.stage {
            DraftStage::Fresh { defaults } => ("fresh", Some(to_json(defaults)?)),
            DraftStage::Kept => ("kept", None),
        };
        let from_json = draft
            .from
            .as_ref()
            .map(to_json)
            .transpose()?
            .unwrap_or_default();
        self.read().execute(
            "INSERT INTO drafts (id, account_id, kind, reply_all, thread_id, target_message_id, started_on_latest, from_addr, to_addrs, cc_addrs, bcc_addrs, subject, body_html, snippet, quote_html, attachments, in_reply_to, references_hdr, updated_at, stage, defaults, waits_for, gmail_draft_id, gmail_message_id, gmail_thread_id, gmail_create_sent, gmail_change_skipped, rev)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)
             ON CONFLICT(id) DO UPDATE SET
               kind = excluded.kind, reply_all = excluded.reply_all, thread_id = excluded.thread_id,
               target_message_id = excluded.target_message_id, started_on_latest = excluded.started_on_latest,
               from_addr = excluded.from_addr, to_addrs = excluded.to_addrs, cc_addrs = excluded.cc_addrs,
               bcc_addrs = excluded.bcc_addrs, subject = excluded.subject, body_html = excluded.body_html,
               snippet = excluded.snippet, quote_html = excluded.quote_html, attachments = excluded.attachments,
               in_reply_to = excluded.in_reply_to, references_hdr = excluded.references_hdr,
               updated_at = excluded.updated_at, stage = excluded.stage, defaults = excluded.defaults,
               waits_for = excluded.waits_for, gmail_draft_id = excluded.gmail_draft_id,
               gmail_message_id = excluded.gmail_message_id, gmail_thread_id = excluded.gmail_thread_id,
               gmail_create_sent = excluded.gmail_create_sent, gmail_change_skipped = excluded.gmail_change_skipped,
               rev = excluded.rev",
            params![
                draft.id,
                draft.account,
                draft.kind,
                draft.reply_all,
                draft.thread,
                draft.target,
                draft.started_on_latest,
                from_json,
                to_json(&draft.to)?,
                to_json(&draft.cc)?,
                to_json(&draft.bcc)?,
                draft.subject,
                draft.body_html,
                draft.snippet,
                draft.quote_html,
                to_json(&draft.attachments)?,
                draft.in_reply_to,
                to_json(&draft.references)?,
                draft.updated_at,
                stage_str,
                defaults_json,
                draft.lifecycle.waits_for,
                draft.lifecycle.gmail_draft_id,
                draft.lifecycle.gmail_message_id,
                draft.lifecycle.gmail_thread_id,
                draft.lifecycle.gmail_create_sent,
                draft.lifecycle.gmail_change_skipped,
                rev,
            ],
            "upsert draft",
        )?;
        self.record().draft(draft.account, draft.id.clone());
        self.stamp_threads(draft.account, [old_thread, draft.thread], rev)?;
        Ok(rev)
    }

    pub fn delete_draft(&mut self, id: &DraftId) -> Result<(), StoreError> {
        let Some((account, thread)) = self.read().optional(
            "SELECT account_id, thread_id FROM drafts WHERE id = ?1",
            [id],
            "read draft before delete",
            |r| Ok((r.get::<_, AccountId>(0)?, r.get::<_, Option<ThreadId>>(1)?)),
        )?
        else {
            return Ok(());
        };
        let rev = self.stamp();
        self.read()
            .execute("DELETE FROM drafts WHERE id = ?1", [id], "delete draft")?;
        self.record().draft(account, id.clone());
        self.stamp_threads(account, [thread], rev)?;
        Ok(())
    }
}
