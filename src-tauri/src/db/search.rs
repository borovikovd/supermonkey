use std::collections::HashMap;

use rusqlite::params;

use crate::model::query::{ListRequirement, MatchTarget, Query, Scope};
use crate::model::{AccountId, Identity, LabelId, MessageFacts, Millis, SystemLabel, ThreadId};

use super::messages::{message_facts_cols, message_facts_from_row};
use super::sql::id_list;
use super::{CANDIDATE_LIMIT, Db, SEARCH_LIMIT, StoreError};

impl Db<'_> {
    pub fn search_threads(
        self,
        account: AccountId,
        query: &Query,
        gmail_hits: &[ThreadId],
    ) -> Result<Vec<ThreadId>, StoreError> {
        let local = if query.searches_locally() && !query.is_empty() {
            self.search_local(account, query)?
        } else {
            Vec::new()
        };
        let list_requirement = query.list_requirement();
        if gmail_hits.is_empty() || list_requirement == ListRequirement::Impossible {
            return Ok(local.into_iter().map(|(tid, _)| tid).collect());
        }
        let mut by_id: HashMap<ThreadId, Millis> = local.into_iter().collect();
        let encoded = id_list(gmail_hits)?;
        let scope = query.scope();
        let normal_scope = !matches!(
            scope,
            Scope::Trash | Scope::Spam | Scope::Anywhere | Scope::All
        );
        self.visit(
            "SELECT id, sort_time, has_live, EXISTS (SELECT 1 FROM messages m WHERE m.thread_id = threads.id AND m.is_draft = 0 AND (NOT ?3 OR m.is_live = 1) AND m.is_list = 1) FROM threads WHERE account_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
            params![account, encoded, normal_scope],
            "load gmail search hits",
            |r| {
                let tid: ThreadId = r.get(0)?;
                let time: Millis = r.get(1)?;
                let has_live: bool = r.get(2)?;
                let from_list: bool = r.get(3)?;
                let in_scope = has_live
                    || matches!(
                        scope,
                        Scope::Trash | Scope::Spam | Scope::Anywhere | Scope::All
                    );
                let list_ok = match list_requirement {
                    ListRequirement::Any => true,
                    ListRequirement::OnlyList => from_list,
                    ListRequirement::ExcludeList => !from_list,
                    ListRequirement::Impossible => false,
                };
                if in_scope && list_ok {
                    by_id.insert(tid, time);
                }
                Ok(())
            },
        )?;
        let mut sorted: Vec<(ThreadId, Millis)> = by_id.into_iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        Ok(sorted.into_iter().map(|(tid, _)| tid).collect())
    }

    fn search_local(
        self,
        account: AccountId,
        query: &Query,
    ) -> Result<Vec<(ThreadId, Millis)>, StoreError> {
        let fts = query.to_fts5();
        if !query.needs_post_filter()
            && let Some(fts_expr) = &fts
        {
            return self.search_fts_only(account, fts_expr);
        }
        let scope = query.scope();
        let candidates = self.search_candidates(account, fts.as_deref(), scope)?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let Some(acct) = self.account(account)? else {
            return Ok(Vec::new());
        };
        let identity = acct.into_identity();
        let user_labels = self.user_label_names(account)?;
        let needs_body = query.reads_body();
        let mut matched = Vec::new();
        for (tid, sort_time, snoozed) in candidates {
            if self.thread_matches_search(
                tid,
                query,
                scope,
                &user_labels,
                &identity,
                snoozed,
                needs_body,
            )? {
                matched.push((tid, sort_time));
                if matched.len() >= SEARCH_LIMIT {
                    break;
                }
            }
        }
        Ok(matched)
    }

    fn search_fts_only(
        self,
        account: AccountId,
        fts: &str,
    ) -> Result<Vec<(ThreadId, Millis)>, StoreError> {
        let limit = i64::try_from(SEARCH_LIMIT).unwrap_or(500);
        self.all(
            "SELECT DISTINCT t.id, t.sort_time FROM messages_fts f
             JOIN messages m ON m.id = f.rowid
             JOIN threads t ON t.id = m.thread_id
             WHERE f.messages_fts MATCH ?2 AND m.account_id = ?1 AND m.is_live = 1 AND t.has_live = 1
             ORDER BY t.sort_time DESC, t.id DESC LIMIT ?3",
            params![account, fts, limit],
            "fts search threads",
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    fn search_candidates(
        self,
        account: AccountId,
        fts: Option<&str>,
        scope: Scope,
    ) -> Result<Vec<(ThreadId, Millis, bool)>, StoreError> {
        let limit = i64::try_from(CANDIDATE_LIMIT).unwrap_or(5000);
        let live_only = matches!(scope, Scope::Normal);
        if let Some(fts_expr) = fts {
            self.all(
                "SELECT DISTINCT t.id, t.sort_time, t.snooze_until IS NOT NULL
                 FROM messages_fts f
                 JOIN messages m ON m.id = f.rowid
                 JOIN threads t ON t.id = m.thread_id
                 WHERE f.messages_fts MATCH ?2 AND m.account_id = ?1 AND (NOT ?3 OR t.has_live = 1)
                 ORDER BY t.sort_time DESC, t.id DESC LIMIT ?4",
                params![account, fts_expr, live_only, limit],
                "fts candidate threads",
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        } else {
            self.all(
                "SELECT t.id, t.sort_time, t.snooze_until IS NOT NULL
                 FROM threads t WHERE t.account_id = ?1 AND (NOT ?2 OR t.has_live = 1)
                 ORDER BY t.sort_time DESC, t.id DESC LIMIT ?3",
                params![account, live_only, limit],
                "scan candidate threads",
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "search matching combines thread metadata, query AST, scope, and account context"
    )]
    fn thread_matches_search(
        self,
        tid: ThreadId,
        query: &Query,
        scope: Scope,
        user_labels: &HashMap<LabelId, String>,
        identity: &Identity,
        snoozed: bool,
        needs_body: bool,
    ) -> Result<bool, StoreError> {
        let rows = self.load_search_messages(tid, needs_body)?;
        for (msg, body) in rows {
            if !admits_message(&msg, scope) {
                continue;
            }
            let target = MatchTarget::search(&msg, &body, user_labels, identity, snoozed);
            if query.matches_search(&target) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn load_search_messages(
        self,
        tid: ThreadId,
        needs_body: bool,
    ) -> Result<Vec<(MessageFacts, String)>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                message_facts_cols!(),
                ", CASE WHEN ?2 THEN COALESCE(body_text, snippet) ELSE '' END FROM messages WHERE thread_id = ?1"
            ),
            params![tid, needs_body],
            "load search messages",
            |r| Ok((message_facts_from_row(r)?, r.get(16)?)),
        )
    }
}

fn admits_message(msg: &MessageFacts, scope: Scope) -> bool {
    match scope {
        Scope::Normal => msg.is_live(),
        Scope::Trash => !msg.is_draft && msg.has(SystemLabel::Trash),
        Scope::Spam => !msg.is_draft && msg.has(SystemLabel::Spam),
        Scope::Drafts => msg.is_draft,
        Scope::Anywhere => !msg.is_draft,
        Scope::All => true,
    }
}
