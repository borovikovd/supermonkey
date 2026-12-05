use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::domain::contacts::{contact_matches, is_excluded, rank};
use crate::domain::snooze::snooze_picker;
use crate::domain::{
    AccountId, AttachmentId, DraftId, LabelId, MessageId, NoticeId, OutboxId, PinKind, SplitId,
    ThreadId, UndoEntryId,
};
use crate::ipc::{
    AccountSummary, AppState, BlockResult, BlockedSenders, ContactSuggestion, ConversationData,
    DraftAttachment, DraftSave, DraftState, LaunchInfo, ListQuery, ListRow, ListSnapshot,
    MessageBody, ModifyAction, Setting, SnoozeChoice, SplitInfo, Unsubscribed,
};
use crate::store::{Priority as StorePriority, StoreError};

use super::actions::{
    apply_close_composer, apply_close_toast, apply_create_label, apply_discard_draft, apply_modify,
    apply_pin, apply_remove_account, apply_save_draft, apply_save_splits, apply_send_draft,
    apply_setting, apply_undo, sweep_untouched_drafts,
};
use super::attachments::open_attachment;
use super::drafts::{MAX_ATTACHMENT_BYTES, has_carried_sources_needing_download};
use super::events::Effect;
use super::queries::{
    fetch_rows, project_account_summary, project_app_state, project_conversation, project_draft,
    project_list,
};
use super::unwanted::{
    block_sender, list_blocked_senders, sender_threads, unblock_sender, unsubscribe_thread,
};
use super::{Core, CoreError};

const MAX_AUTOCOMPLETE: usize = 6;

impl Core {
    pub async fn connect(&self) -> Result<LaunchInfo, CoreError> {
        self.presence.lock().reset();
        self.listings.reset();
        self.writer
            .call(StorePriority::Ui, |tx, state| {
                sweep_untouched_drafts(tx, state)?;
                Ok::<_, StoreError>(())
            })
            .await?;
        let max_attachment_bytes = u32::try_from(MAX_ATTACHMENT_BYTES).unwrap_or(u32::MAX);
        Ok(LaunchInfo {
            rev: self.notifier.latest_rev(),
            debug: cfg!(debug_assertions),
            max_attachment_bytes,
        })
    }

    pub fn get_app_state(&self) -> Result<AppState, CoreError> {
        let online = self.network.is_online();
        Ok(self.pool.with(|db| project_app_state(db, online))?)
    }

    pub fn get_account_summary(
        &self,
        account: AccountId,
    ) -> Result<Option<AccountSummary>, CoreError> {
        Ok(self.pool.with(|db| project_account_summary(db, account))?)
    }

    pub fn get_list(&self, key: &ListQuery) -> Result<ListSnapshot, CoreError> {
        let listing = self.listings.state_for(key);
        Ok(self
            .pool
            .with(|db| project_list(db, key, &listing, &self.clock))?)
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

    pub fn get_conversation(
        &self,
        thread: ThreadId,
        trash_mode: bool,
        open: bool,
    ) -> Result<ConversationData, CoreError> {
        self.presence.lock().watch_thread(thread, open);
        let rev = self.notifier.latest_rev();
        let (account, data) = self.pool.with(|db| {
            let acct = db.thread_row(thread)?.map(|r| r.account);
            let data = project_conversation(db, thread, trash_mode, rev)?;
            Ok::<_, StoreError>((acct, data))
        })?;
        if let Some(acct) = account {
            self.accounts.open_conversation(acct, thread);
        }
        Ok(data)
    }

    pub fn close_conversation(&self, thread: ThreadId, open: bool) {
        self.presence.lock().unwatch_thread(thread, open);
    }

    pub fn open_draft(&self, draft: DraftId) -> Result<DraftState, CoreError> {
        self.presence.lock().open_draft(draft.clone());
        let rev = self.notifier.latest_rev();
        let (rec_info, state) = self.pool.with(|db| {
            let rec = db.draft(&draft)?;
            let needs_thread = rec
                .as_ref()
                .filter(|r| !r.in_outbox && r.lifecycle.waits_for.is_some())
                .and_then(|r| r.thread.map(|t| (r.account, t)));
            let needs_att = rec
                .as_ref()
                .filter(|r| !r.in_outbox && has_carried_sources_needing_download(r))
                .map(|r| r.account);
            let state = project_draft(db, &draft, rev)?;
            Ok::<_, StoreError>(((needs_thread, needs_att), state))
        })?;
        if state.gone {
            self.presence.lock().close_draft(&draft);
        } else {
            if let Some((acct, thread)) = rec_info.0 {
                self.accounts.open_conversation(acct, thread);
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

    pub fn get_draft(&self, draft: &DraftId) -> Result<DraftState, CoreError> {
        let rev = self.notifier.latest_rev();
        Ok(self.pool.with(|db| project_draft(db, draft, rev))?)
    }

    pub async fn modify_threads(
        &self,
        action: ModifyAction,
    ) -> Result<Option<UndoEntryId>, CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_modify(tx, state, action)
            })
            .await
    }

    pub async fn create_label(
        &self,
        account: AccountId,
        id: LabelId,
        name: String,
        apply: Option<ModifyAction>,
    ) -> Result<Option<UndoEntryId>, CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_create_label(tx, state, account, &id, &name, apply)
            })
            .await
    }

    pub async fn undo(
        &self,
        account: AccountId,
        entry: Option<UndoEntryId>,
    ) -> Result<bool, CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_undo(tx, state, account, entry)
            })
            .await
    }

    pub async fn save_draft(&self, draft: DraftId, save: DraftSave) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_save_draft(tx, state, draft, save)
            })
            .await
    }

    pub async fn close_composer(&self, draft: DraftId) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_close_composer(tx, state, draft)
            })
            .await
    }

    pub async fn send_draft(&self, draft: DraftId) -> Result<UndoEntryId, CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_send_draft(tx, state, draft)
            })
            .await
    }

    pub async fn discard_draft(&self, draft: DraftId) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_discard_draft(tx, state, draft)
            })
            .await
    }

    pub async fn close_toast(&self, outbox: OutboxId) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_close_toast(tx, state, outbox)
            })
            .await
    }

    pub async fn ack_notice(&self, notice: NoticeId) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, _state| {
                tx.delete_notice(notice)?;
                Ok::<_, CoreError>(())
            })
            .await
    }

    pub async fn set_setting(&self, setting: Setting) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_setting(tx, state, setting)
            })
            .await
    }

    pub async fn pin_split(
        &self,
        account: AccountId,
        kind: PinKind,
        value: String,
        split: SplitId,
    ) -> Result<UndoEntryId, CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, _state| {
                apply_pin(tx, account, kind, &value, split)
            })
            .await
    }

    pub async fn save_splits(
        &self,
        account: AccountId,
        splits: Vec<SplitInfo>,
        deleted: Vec<SplitId>,
    ) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, _state| {
                apply_save_splits(tx, account, splits, &deleted)
            })
            .await
    }

    pub async fn remove_account(&self, account: AccountId) -> Result<(), CoreError> {
        self.writer
            .call(StorePriority::Ui, move |tx, state| {
                apply_remove_account(tx, state, account)
            })
            .await
    }

    pub fn fetch_rows(&self, drafts: bool, keys: Vec<String>) -> Result<Vec<ListRow>, CoreError> {
        Ok(self.pool.with(|db| fetch_rows(db, drafts, keys))?)
    }

    pub fn get_bodies(&self, ids: &[MessageId]) -> Result<Vec<MessageBody>, CoreError> {
        Ok(self.pool.with(|db| {
            let rows = db.message_bodies(ids)?;
            Ok::<_, StoreError>(
                rows.into_iter()
                    .map(|r| MessageBody {
                        id: r.id,
                        html: r.html,
                        quote_html: r.quote_html,
                    })
                    .collect(),
            )
        })?)
    }

    pub fn autocomplete(
        &self,
        account: AccountId,
        query: &str,
    ) -> Result<Vec<ContactSuggestion>, CoreError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.clock.now();
        Ok(self.pool.with(|db| {
            let Some(acct) = db.account(account)? else {
                return Ok::<_, StoreError>(Vec::new());
            };
            let identity = acct.into_identity();
            let candidates = db.contact_candidates(account, trimmed)?;
            let mut scored = Vec::new();
            for stats in candidates {
                if is_excluded(&stats, &identity) {
                    continue;
                }
                let Some(span) = contact_matches(&stats.name, &stats.email, trimmed) else {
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
        })?)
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

    pub fn sender_threads(
        &self,
        account: AccountId,
        thread: ThreadId,
    ) -> Result<Vec<ThreadId>, CoreError> {
        sender_threads(account, thread, &self.pool)
    }

    pub async fn add_attachment(
        &self,
        draft: DraftId,
        filename: String,
        mime_type: String,
        data: &str,
    ) -> Result<DraftAttachment, CoreError> {
        let bytes = STANDARD
            .decode(data.trim())
            .map_err(|err| CoreError::other(format!("Couldn't read attachment data: {err}")))?;
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(CoreError::other("Attachment exceeds the 25 MB limit"));
        }
        let existing = self.pool.with(|db| db.draft(&draft))?;
        let Some(rec) = existing else {
            return Err(CoreError::draft_gone());
        };
        if rec.in_outbox {
            return Err(CoreError::draft_gone());
        }

        let (att_id, path) = self
            .files
            .store_attachment(&draft, &filename, &bytes)
            .map_err(|e| CoreError::internal(e.to_string()))?;
        let path_str = path.to_string_lossy().into_owned();
        let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);

        let still_exists = self
            .writer
            .call(StorePriority::Ui, move |tx, _state| {
                Ok::<_, StoreError>(tx.read().draft(&draft)?.is_some_and(|d| !d.in_outbox))
            })
            .await?;
        if !still_exists {
            super::log_err("remove unattached file", std::fs::remove_file(&path));
            return Err(CoreError::draft_gone());
        }

        Ok(DraftAttachment {
            id: att_id,
            filename,
            mime_type,
            size,
            path: Some(path_str),
            source: None,
        })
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
