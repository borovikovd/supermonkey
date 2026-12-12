use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use parking_lot::Mutex;

use crate::db::{Db, DraftAttachmentItem, Priority as StorePriority, WriteTx};
use crate::model::contacts::{contact_matches_lower, is_excluded, rank};
use crate::model::ipc::{
    AccountSummary, ActionOutcome, AppState, BlockResult, BlockedSenders, CommittedUndo,
    ContactSuggestion, ConversationData, DraftAttachment, DraftSave, DraftState, LaunchInfo,
    ListQuery, ListRow, ListSnapshot, MessageBody, Setting, SnoozeChoice, SplitInfo, UndoOutcome,
    Unsubscribed,
};
use crate::model::snooze::snooze_picker;
use crate::model::{
    AccountId, AttachmentId, DraftId, LabelId, MessageId, NoticeId, OutboxId, PinKind, Rev,
    SplitId, ThreadAction, ThreadId, UndoEntryId,
};

use super::actions::{
    apply_add_attachment, apply_close_composer, apply_close_toast, apply_create_label,
    apply_discard_draft, apply_pin, apply_remove_account, apply_save_draft, apply_save_splits,
    apply_send_draft, apply_setting, apply_thread_action, apply_undo, sweep_untouched_drafts,
};
use super::attachments::open_attachment;
use super::drafts::has_carried_sources_needing_download;
use super::events::Effect;
use super::files::MAX_ATTACHMENT_BYTES;
use super::queries::{
    fetch_rows, project_account_summary, project_app_state, project_conversation, project_draft,
    project_draft_record, project_list,
};
use super::unwanted::{
    block_sender, list_blocked_senders, sender_threads, unblock_sender, unsubscribe_thread,
};
use super::writer_state::{Presence, WriterState};
use super::{Core, CoreError};

const MAX_AUTOCOMPLETE: usize = 6;

struct DraftOpenGuard<'a> {
    presence: &'a Mutex<Presence>,
    draft: Option<DraftId>,
}

impl<'a> DraftOpenGuard<'a> {
    fn enter(presence: &'a Mutex<Presence>, draft: DraftId) -> Self {
        presence.lock().open_draft(draft.clone());
        Self {
            presence,
            draft: Some(draft),
        }
    }

    fn disarm(&mut self) {
        self.draft = None;
    }
}

impl Drop for DraftOpenGuard<'_> {
    fn drop(&mut self) {
        if let Some(draft) = self.draft.take() {
            self.presence.lock().close_draft(&draft);
        }
    }
}

impl Core {
    async fn read_ui<T, F>(&self, job: F) -> Result<T, CoreError>
    where
        T: Send + 'static,
        F: FnOnce(Db<'_>) -> Result<T, CoreError> + Send + 'static,
    {
        self.pool.read(job).await
    }

    async fn write_ui<T, F>(&self, job: F) -> Result<T, CoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTx<'_>, &mut WriterState) -> Result<T, CoreError> + Send + 'static,
    {
        self.writer.call(StorePriority::Ui, job).await
    }

    async fn write_ui_rev<T, F>(&self, job: F) -> Result<(Rev, T), CoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTx<'_>, &mut WriterState) -> Result<T, CoreError> + Send + 'static,
    {
        self.writer.call_with_rev(StorePriority::Ui, job).await
    }

    pub async fn connect(&self) -> Result<LaunchInfo, CoreError> {
        self.presence.lock().reset();
        self.listings.reset();
        self.write_ui(|tx, state| {
            sweep_untouched_drafts(tx, state)?;
            Ok(())
        })
        .await?;
        let max_attachment_bytes = u32::try_from(MAX_ATTACHMENT_BYTES).unwrap_or(u32::MAX);
        let starter_splits = crate::model::STARTER_SPLITS
            .iter()
            .map(|s| crate::model::ipc::StarterSplitInfo {
                name: s.name.to_owned(),
                query: s.query.to_owned(),
            })
            .collect();
        Ok(LaunchInfo {
            event_seq: self.notifier.latest_seq(),
            debug: cfg!(debug_assertions),
            max_attachment_bytes,
            starter_splits,
        })
    }

    pub async fn get_app_state(&self) -> Result<AppState, CoreError> {
        let online = self.network.is_online();
        self.read_ui(move |db| Ok(project_app_state(db, online)?))
            .await
    }

    pub async fn get_account_summary(
        &self,
        account: AccountId,
    ) -> Result<Option<AccountSummary>, CoreError> {
        self.read_ui(move |db| Ok(project_account_summary(db, account)?))
            .await
    }

    pub async fn get_list(&self, key: ListQuery) -> Result<ListSnapshot, CoreError> {
        let listing = self.listings.state_for(&key);
        let clock = self.clock.clone();
        self.read_ui(move |db| Ok(project_list(db, &key, &listing, &clock)?))
            .await
    }

    pub fn watch_listing(&self, key: ListQuery) {
        self.listings.watch(key);
    }

    pub fn unwatch_listing(&self, key: &ListQuery) {
        self.listings.unwatch(key);
    }

    pub fn more_results(&self, key: &ListQuery) {
        self.listings.more_results(key);
    }

    pub async fn get_conversation(
        &self,
        thread: ThreadId,
        trash_mode: bool,
        open: bool,
    ) -> Result<ConversationData, CoreError> {
        let (account, data) = self
            .read_ui(move |db| Ok(project_conversation(db, thread, trash_mode)?))
            .await?;
        self.presence.lock().watch_thread(thread, open);
        if let Some(acct) = account {
            self.accounts.open_conversation(acct, thread).await;
        }
        Ok(data)
    }

    pub fn close_conversation(&self, thread: ThreadId, open: bool) {
        self.presence.lock().unwatch_thread(thread, open);
    }

    pub async fn open_draft(&self, draft: DraftId) -> Result<DraftState, CoreError> {
        let mut guard = DraftOpenGuard::enter(&self.presence, draft.clone());
        let lookup = draft.clone();
        let (rec_info, state) = self
            .read_ui(move |db| {
                let rev = db.rev()?;
                let rec = db.draft(&lookup)?;
                let needs_thread = rec
                    .as_ref()
                    .filter(|r| !r.in_outbox && r.lifecycle.waits_for.is_some())
                    .and_then(|r| r.thread.map(|t| (r.account, t)));
                let needs_att = rec
                    .as_ref()
                    .filter(|r| !r.in_outbox && has_carried_sources_needing_download(r))
                    .map(|r| r.account);
                let state = project_draft_record(rec, lookup, rev);
                Ok(((needs_thread, needs_att), state))
            })
            .await?;
        if !state.gone {
            guard.disarm();
            if let Some((acct, thread)) = rec_info.0 {
                self.accounts.open_conversation(acct, thread).await;
            }
            if let Some(acct) = rec_info.1 {
                self.bus.emit(Effect::EnsureDraftAttachments {
                    account: acct,
                    draft,
                });
            }
        }
        Ok(state)
    }

    pub async fn get_draft(&self, draft: DraftId) -> Result<DraftState, CoreError> {
        self.read_ui(move |db| Ok(project_draft(db, draft)?)).await
    }

    pub async fn apply_thread_action(
        &self,
        account: AccountId,
        threads: Vec<ThreadId>,
        action: ThreadAction,
    ) -> Result<ActionOutcome, CoreError> {
        let (rev, undo) = self
            .write_ui_rev(move |tx, s| apply_thread_action(tx, s, account, threads, &action))
            .await?;
        Ok(ActionOutcome { rev, undo })
    }

    pub async fn create_label(
        &self,
        account: AccountId,
        id: LabelId,
        name: String,
        threads: Vec<ThreadId>,
    ) -> Result<ActionOutcome, CoreError> {
        let (rev, undo) = self
            .write_ui_rev(move |tx, s| {
                apply_create_label(tx, s, account, &id, &name)?;
                if threads.is_empty() {
                    Ok(None)
                } else {
                    apply_thread_action(tx, s, account, threads, &ThreadAction::AddLabel(id))
                }
            })
            .await?;
        Ok(ActionOutcome { rev, undo })
    }

    pub async fn undo(
        &self,
        account: AccountId,
        entry: Option<UndoEntryId>,
    ) -> Result<UndoOutcome, CoreError> {
        let (rev, reopen) = self
            .write_ui_rev(move |tx, s| apply_undo(tx, s, account, entry))
            .await?;
        Ok(UndoOutcome { rev, reopen })
    }

    pub async fn save_draft(&self, draft: DraftId, save: DraftSave) -> Result<(), CoreError> {
        self.write_ui(move |tx, s| apply_save_draft(tx, s, draft, save))
            .await
    }

    pub async fn close_composer(&self, draft: DraftId) -> Result<(), CoreError> {
        self.write_ui(move |tx, s| apply_close_composer(tx, s, draft))
            .await
    }

    pub async fn send_draft(&self, draft: DraftId) -> Result<CommittedUndo, CoreError> {
        let (rev, undo) = self
            .write_ui_rev(move |tx, s| apply_send_draft(tx, s, draft))
            .await?;
        Ok(CommittedUndo { rev, undo })
    }

    pub async fn discard_draft(&self, draft: DraftId) -> Result<Rev, CoreError> {
        let (rev, ()) = self
            .write_ui_rev(move |tx, s| apply_discard_draft(tx, s, draft))
            .await?;
        Ok(rev)
    }

    pub async fn close_toast(&self, outbox: OutboxId) -> Result<(), CoreError> {
        self.write_ui(move |tx, s| apply_close_toast(tx, s, outbox))
            .await
    }

    pub async fn ack_notice(&self, notice: NoticeId) -> Result<(), CoreError> {
        self.write_ui(move |tx, _| Ok(tx.delete_notice(notice)?))
            .await
    }

    pub async fn set_setting(&self, setting: Setting) -> Result<(), CoreError> {
        self.write_ui(move |tx, s| apply_setting(tx, s, setting))
            .await
    }

    pub async fn pin_split(
        &self,
        account: AccountId,
        kind: PinKind,
        value: String,
        split: SplitId,
    ) -> Result<CommittedUndo, CoreError> {
        let (rev, undo) = self
            .write_ui_rev(move |tx, _| apply_pin(tx, account, kind, &value, split))
            .await?;
        Ok(CommittedUndo { rev, undo })
    }

    pub async fn save_splits(
        &self,
        account: AccountId,
        splits: Vec<SplitInfo>,
        deleted: Vec<SplitId>,
    ) -> Result<(), CoreError> {
        self.write_ui(move |tx, _| apply_save_splits(tx, account, splits, &deleted))
            .await
    }

    pub async fn remove_account(&self, account: AccountId) -> Result<(), CoreError> {
        self.write_ui(move |tx, s| apply_remove_account(tx, s, account))
            .await
    }

    pub async fn fetch_rows(
        &self,
        drafts: bool,
        keys: Vec<String>,
    ) -> Result<Vec<ListRow>, CoreError> {
        self.read_ui(move |db| Ok(fetch_rows(db, drafts, keys)?))
            .await
    }

    pub async fn get_bodies(&self, ids: Vec<MessageId>) -> Result<Vec<MessageBody>, CoreError> {
        self.read_ui(move |db| {
            let rows = db.message_bodies(&ids)?;
            Ok(rows
                .into_iter()
                .map(|r| MessageBody {
                    id: r.id,
                    html: r.html,
                    quote_html: r.quote_html,
                })
                .collect())
        })
        .await
    }

    pub async fn autocomplete(
        &self,
        account: AccountId,
        query: String,
    ) -> Result<Vec<ContactSuggestion>, CoreError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let now = self.clock.now();
        self.read_ui(move |db| {
            let trimmed = query.trim();
            let lower_needle = trimmed.to_lowercase();
            let Some(acct) = db.account(account)? else {
                return Ok(Vec::new());
            };
            let identity = acct.into_identity();
            let candidates = db.contact_candidates(account, trimmed)?;
            let mut scored = Vec::new();
            for stats in candidates {
                if is_excluded(&stats, &identity) {
                    continue;
                }
                let Some(span) = contact_matches_lower(&stats.name, &stats.email, &lower_needle)
                else {
                    continue;
                };
                let r = rank(&stats, now);
                scored.push((r, stats, span));
            }
            scored.sort_by(|a, b| a.0.cmp_desc(b.0).then_with(|| a.1.email.cmp(&b.1.email)));
            scored.truncate(MAX_AUTOCOMPLETE);
            Ok(scored
                .into_iter()
                .map(|(_, stats, span)| ContactSuggestion {
                    name: stats.name,
                    email: stats.email,
                    match_field: span.field.as_str().to_owned(),
                    match_start: span.start,
                    match_end: span.end,
                })
                .collect())
        })
        .await
    }

    pub async fn add_account(&self) -> Result<AccountId, CoreError> {
        self.accounts.add_account(self.platform.as_ref()).await
    }

    pub async fn sign_in_again(&self, account: AccountId) -> Result<(), CoreError> {
        self.accounts
            .sign_in_again(account, self.platform.as_ref())
            .await
    }

    pub async fn open_attachment(&self, attachment: AttachmentId) -> Result<(), CoreError> {
        open_attachment(
            attachment,
            &self.data_dir,
            &self.accounts,
            &self.pool,
            &self.writer,
            &self.clock,
            self.platform.as_ref(),
        )
        .await
    }

    pub fn open_url(&self, url: &str) -> Result<(), CoreError> {
        let parsed =
            url::Url::parse(url).map_err(|err| CoreError::other(format!("Invalid URL: {err}")))?;
        if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
            return Err(CoreError::other("Unsupported link scheme"));
        }
        self.platform.open_url(parsed.as_str())
    }

    pub async fn unsubscribe(
        &self,
        account: AccountId,
        thread: ThreadId,
    ) -> Result<Unsubscribed, CoreError> {
        unsubscribe_thread(
            account,
            thread,
            &self.accounts,
            &self.pool,
            &self.http,
            &self.clock,
            self.platform.as_ref(),
        )
        .await
    }

    pub async fn block(
        &self,
        account: AccountId,
        thread: ThreadId,
        domain: bool,
    ) -> Result<BlockResult, CoreError> {
        block_sender(account, thread, domain, &self.accounts, &self.pool).await
    }

    pub async fn blocked_senders(&self, account: AccountId) -> Result<BlockedSenders, CoreError> {
        list_blocked_senders(account, &self.accounts).await
    }

    pub async fn unblock(&self, account: AccountId, id: &str) -> Result<(), CoreError> {
        unblock_sender(account, id, &self.accounts).await
    }

    pub async fn sender_threads(
        &self,
        account: AccountId,
        thread: ThreadId,
    ) -> Result<Vec<ThreadId>, CoreError> {
        self.read_ui(move |db| sender_threads(db, account, thread))
            .await
    }

    pub async fn add_attachment(
        &self,
        draft: DraftId,
        filename: String,
        mime_type: String,
        data: String,
    ) -> Result<DraftAttachment, CoreError> {
        let bytes = tokio::task::spawn_blocking(move || {
            let decoded = STANDARD
                .decode(data.trim())
                .map_err(|err| CoreError::other(format!("Couldn't read attachment data: {err}")))?;
            if decoded.len() > MAX_ATTACHMENT_BYTES {
                return Err(CoreError::other("Attachment exceeds the 25 MB limit"));
            }
            Ok(decoded)
        })
        .await
        .map_err(|err| CoreError::internal(err.to_string()))??;
        let lookup = draft.clone();
        let existing = self.read_ui(move |db| Ok(db.draft(&lookup)?)).await?;
        let Some(rec) = existing else {
            return Err(CoreError::draft_gone());
        };
        if rec.in_outbox {
            return Err(CoreError::draft_gone());
        }

        let files = self.files.clone();
        let draft_for_store = draft.clone();
        let name_for_store = filename.clone();
        let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
        let (att_id, path) = tokio::task::spawn_blocking(move || {
            files
                .store_attachment(&draft_for_store, &name_for_store, &bytes)
                .map_err(|e| CoreError::internal(e.to_string()))
        })
        .await
        .map_err(|err| CoreError::internal(err.to_string()))??;
        let path_str = path.to_string_lossy().into_owned();

        let item = DraftAttachmentItem {
            id: att_id,
            filename,
            mime_type,
            size,
            path: Some(path_str),
            source: None,
            gmail_att_id: None,
        };
        let committed = self
            .write_ui(move |tx, state| apply_add_attachment(tx, state, &draft, item))
            .await;
        match committed {
            Ok(Some(att)) => Ok(att),
            Ok(None) => {
                cleanup_unattached_file(path).await;
                Err(CoreError::draft_gone())
            }
            Err(err) => {
                cleanup_unattached_file(path).await;
                Err(err)
            }
        }
    }

    pub fn snooze_options(&self, text: &str) -> Vec<SnoozeChoice> {
        snooze_picker(text, &self.clock.local_now())
            .into_iter()
            .map(|p| SnoozeChoice {
                label: p.label,
                at: p.at,
            })
            .collect()
    }
}

async fn cleanup_unattached_file(path: std::path::PathBuf) {
    super::log_err(
        "join attachment cleanup",
        tokio::task::spawn_blocking(move || {
            super::log_err("remove unattached file", std::fs::remove_file(&path));
            if let Some(dir) = path.parent() {
                let _removed = std::fs::remove_dir(dir).is_ok();
            }
        })
        .await,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_open_guard_rolls_back_unless_disarmed() {
        let presence = Mutex::new(Presence::default());
        let first = DraftId("d-1".to_owned());
        {
            let _guard = DraftOpenGuard::enter(&presence, first.clone());
            assert!(
                presence.lock().is_draft_open(&first),
                "guard marks draft open"
            );
        }
        assert!(
            !presence.lock().is_draft_open(&first),
            "dropping armed guard closes draft in presence"
        );

        let second = DraftId("d-2".to_owned());
        {
            let mut guard = DraftOpenGuard::enter(&presence, second.clone());
            guard.disarm();
        }
        assert!(
            presence.lock().is_draft_open(&second),
            "disarmed guard keeps draft open"
        );
    }
}
