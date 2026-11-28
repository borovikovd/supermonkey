use crate::app::effects::{
    Effect, Effects, MailView, MessageLabels, ModifyThreads, StepOps, ThreadMeta,
};
use crate::app::model::{
    AccountId, ActionNo, DraftId, DraftRecord, GmailMessageId, LabelId, Millis, OpKind, OutboxId,
    OutboxItem, SplitId, Thread, ThreadId, UndoAction, UndoEntryId,
};
use crate::infra::store::{Db, MessageRecord, NewOp, StoreError, WriteTx};

use super::drafts::is_blank_html;
use super::events;
use super::writer_state::{
    CreateLabelOpPayloadRef, ModifyOpPayloadRef, SubOp, ThreadChangeRef, WriterState,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct EngineView<'c>(pub(crate) Db<'c>);

impl MailView for EngineView<'_> {
    type Error = StoreError;

    fn account_exists(&self, account: AccountId) -> Result<bool, StoreError> {
        Ok(self.0.account(account)?.is_some())
    }

    fn account_email(&self, account: AccountId) -> Result<Option<String>, StoreError> {
        Ok(self.0.account(account)?.map(|acct| acct.email))
    }

    fn account_ids(&self) -> Result<Vec<AccountId>, StoreError> {
        Ok(self.0.accounts()?.into_iter().map(|acct| acct.id).collect())
    }

    fn thread_meta(&self, thread: ThreadId) -> Result<Option<ThreadMeta>, StoreError> {
        Ok(self.0.thread_row(thread)?.map(|row| ThreadMeta {
            account: row.account,
            snooze_until: row.snooze_until,
        }))
    }

    fn thread(&self, thread: ThreadId) -> Result<Thread, StoreError> {
        Ok(Thread::new(
            self.0
                .thread_messages(thread)?
                .into_iter()
                .map(MessageRecord::into_facts)
                .collect(),
        ))
    }

    fn message_by_gmail(
        &self,
        account: AccountId,
        gmail_id: &GmailMessageId,
    ) -> Result<Option<MessageLabels>, StoreError> {
        Ok(self
            .0
            .message_by_gmail(account, gmail_id)?
            .map(|msg| MessageLabels {
                id: msg.id,
                thread: msg.thread,
                labels: msg.labels,
            }))
    }

    fn due_snoozes(&self, now: Millis) -> Result<Vec<(AccountId, ThreadId)>, StoreError> {
        self.0.due_snoozes(now)
    }

    fn undo_entry(
        &self,
        account: AccountId,
        entry: UndoEntryId,
    ) -> Result<Option<UndoAction>, StoreError> {
        Ok(self.0.undo_entry(account, entry)?.map(|rec| rec.action))
    }

    fn split_ids(&self, account: AccountId) -> Result<Vec<SplitId>, StoreError> {
        Ok(self.0.splits(account)?.into_iter().map(|s| s.id).collect())
    }

    fn draft(&self, id: &DraftId) -> Result<Option<DraftRecord>, StoreError> {
        self.0.draft(id)
    }

    fn drafts_for_account(&self, account: AccountId) -> Result<Vec<DraftRecord>, StoreError> {
        self.0.drafts_for_account(account)
    }

    fn outbox(&self, id: OutboxId) -> Result<Option<OutboxItem>, StoreError> {
        Ok(self.0.outbox_row(id)?.map(|rec| rec.item))
    }

    fn outbox_draft_ids(&self, account: AccountId) -> Result<Vec<DraftId>, StoreError> {
        Ok(self
            .0
            .outbox_for_account(account)?
            .into_iter()
            .map(|rec| rec.item.draft)
            .collect())
    }

    fn outbox_all(&self) -> Result<Vec<OutboxItem>, StoreError> {
        Ok(self
            .0
            .outbox_all()?
            .into_iter()
            .map(|rec| rec.item)
            .collect())
    }

    fn attachment_files(&self, account: AccountId) -> Result<Vec<String>, StoreError> {
        self.0.attachment_files(account)
    }

    fn is_blank_html(&self, html: &str) -> bool {
        is_blank_html(html)
    }
}

pub(crate) fn execute_effects(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    effects: Effects,
) -> Result<(), StoreError> {
    for effect in effects {
        execute(tx, state, effect)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per effect, each a single store call, staged subscription change or post-commit effect"
)]
fn execute(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    effect: Effect,
) -> Result<(), StoreError> {
    match effect {
        Effect::ModifyThreads(batch) => modify_threads(tx, batch)?,
        Effect::CreateLabel {
            account,
            action,
            id,
            name,
        } => {
            tx.create_local_label(account, &id, &name)?;
            state.freshness.bump_labels(account);
            tx.queue_op(&NewOp {
                account,
                action: Some(action),
                kind: OpKind::CreateLabel,
                draft_id: None,
                gmail_draft_id: None,
                payload: &CreateLabelOpPayloadRef {
                    local_id: &id,
                    name: &name,
                },
            })?;
        }
        Effect::SetPin {
            account,
            kind,
            value,
            split,
            undo,
        } => {
            let previous = tx.set_pin(account, kind, &value, split)?;
            if let Some(entry) = undo {
                tx.record_undo(
                    entry,
                    account,
                    None,
                    &UndoAction::Pin {
                        pin_kind: kind,
                        value,
                        previous,
                    },
                )?;
            }
        }
        Effect::RemovePin {
            account,
            kind,
            value,
        } => tx.remove_pin(account, kind, &value)?,
        Effect::SaveSplits {
            account,
            splits,
            deleted,
        } => tx.save_splits(account, &splits, &deleted)?,
        Effect::SetSetting { account, key, on } => tx.set_setting(account, key, on)?,
        Effect::DeleteNotice(notice) => tx.delete_notice(notice)?,
        Effect::RemoveAccountData(account) => {
            state.freshness.clear_account(account);
            tx.remove_account(account)?;
        }
        Effect::StageReset => state.stage_sub(SubOp::Reset),
        Effect::StageSubscribe { sub, key } => state.stage_sub(SubOp::Subscribe(sub, key)),
        Effect::StageUnsubscribe(sub) => state.stage_sub(SubOp::Unsubscribe(sub)),
        Effect::DropComposer(draft) => state.stage_sub(SubOp::DropComposer(draft)),
        Effect::StopSearching(account) => state.stage_sub(SubOp::StopSearching(account)),
        Effect::KickOps(account) => state.emit(events::Effect::KickOps(account)),
        Effect::KickOutbox(account) => state.emit(events::Effect::KickOutbox(account)),
        Effect::KickSnooze => state.emit(events::Effect::KickSnooze),
        Effect::RefreshBadge => state.emit(events::Effect::RefreshBadge),
        Effect::OpenConversation { account, thread } => {
            state.emit(events::Effect::OpenConversation { account, thread });
        }
        Effect::SubscribeList { sub, account, key } => {
            state.emit(events::Effect::SubscribeList { sub, account, key });
        }
        Effect::MoreResults { sub } => state.emit(events::Effect::MoreResults { sub }),
        Effect::Unsubscribe(sub) => state.emit(events::Effect::Unsubscribe(sub)),
        Effect::ResetSubs => state.emit(events::Effect::ResetSubs),
        Effect::RemoveAccount { account, email } => {
            state.emit(events::Effect::RemoveAccount { account, email });
        }
        Effect::RemoveDraftFiles(draft) => state.emit(events::Effect::RemoveDraftFiles(draft)),
        Effect::RemoveAttachmentFiles(files) => {
            state.emit(events::Effect::RemoveAttachmentFiles(files));
        }
        Effect::EnsureDraftAttachments { account, draft } => {
            state.emit(events::Effect::EnsureDraftAttachments { account, draft });
        }
        Effect::ReloadDraftFromGmail {
            account,
            draft,
            gmail_draft_id,
        } => state.emit(events::Effect::ReloadDraftFromGmail {
            account,
            draft,
            gmail_draft_id,
        }),
    }
    Ok(())
}

fn modify_threads(tx: &mut WriteTx<'_>, batch: ModifyThreads) -> Result<(), StoreError> {
    let ModifyThreads {
        account,
        action,
        add,
        remove,
        steps,
        undo,
    } = batch;
    let mut changes = Vec::new();
    for step in steps {
        let thread = step.change.thread;
        for (message, labels) in &step.labels {
            tx.set_message_labels(*message, labels)?;
        }
        if step.write_snooze {
            tx.set_thread_snooze(thread, step.change.snooze_after)?;
        }
        tx.derive_thread(thread)?;
        let revert = ThreadChangeRef {
            thread,
            messages: &step.change.messages,
            snooze_before: step.change.snooze_before,
            snooze_after: step.change.snooze_after,
        };
        let target = OpTarget {
            account,
            action,
            revert,
        };
        match &step.ops {
            StepOps::None => {}
            StepOps::Changed => {
                let ids: Vec<&GmailMessageId> =
                    step.change.messages.iter().map(|mc| &mc.gmail_id).collect();
                queue_modify(tx, target, &ids, &add, &remove)?;
            }
            StepOps::Scope(scope) => {
                let ids: Vec<&GmailMessageId> = scope.iter().collect();
                queue_modify(tx, target, &ids, &add, &remove)?;
            }
            StepOps::Groups(groups) => {
                for group in groups {
                    let ids: Vec<&GmailMessageId> = group.gmail_msg_ids.iter().collect();
                    queue_modify(tx, target, &ids, &group.add, &group.remove)?;
                }
            }
        }
        if undo.is_some() {
            changes.push(step.change);
        }
    }
    if let Some(entry) = undo
        && !changes.is_empty()
    {
        tx.record_undo(entry, account, None, &UndoAction::Mail { threads: changes })?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct OpTarget<'a> {
    account: AccountId,
    action: Option<ActionNo>,
    revert: ThreadChangeRef<'a>,
}

fn queue_modify(
    tx: &mut WriteTx<'_>,
    target: OpTarget<'_>,
    gmail_msg_ids: &[&GmailMessageId],
    add: &[LabelId],
    remove: &[LabelId],
) -> Result<(), StoreError> {
    tx.queue_op(&NewOp {
        account: target.account,
        action: target.action,
        kind: OpKind::Modify,
        draft_id: None,
        gmail_draft_id: None,
        payload: &ModifyOpPayloadRef {
            thread: target.revert.thread,
            gmail_msg_ids,
            add,
            remove,
            revert: target.revert,
        },
    })?;
    Ok(())
}
