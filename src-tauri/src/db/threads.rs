use std::collections::{HashMap, HashSet};

use rusqlite::{Row, params};

use crate::model::{
    AccountId, DraftId, GmailThreadId, HistoryId, LabelId, LabelSet, Millis, Rev, Router, SplitId,
    SystemLabel, Thread, ThreadId, View,
};

use super::attachments::AttachmentRecord;
use super::messages::MessageRecord;
use super::sql::id_list;
use super::tx::CachedRouting;
use super::{Db, StoreError, Table, WriteTx};

macro_rules! thread_row_cols {
    () => {
        "t.id, t.account_id, t.gmail_id, t.subject, t.snippet, t.sender, t.sender_email, t.sort_time, t.message_count, t.unread, t.has_attachments, t.has_live, t.in_inbox, t.snooze_until, t.split_id, t.history_id, t.rev"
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
pub struct ConversationView {
    pub thread: ThreadRow,
    pub messages: Vec<(MessageRecord, Vec<AttachmentRecord>)>,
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
        let msgs = self.conversation_messages(id, trash_mode)?;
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

    pub fn thread_facts(self, id: ThreadId) -> Result<Thread, StoreError> {
        let facts = self.load_message_facts(id)?;
        Ok(Thread::new(facts))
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
