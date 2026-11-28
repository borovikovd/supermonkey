use crate::app::contract::{DraftFields, RejectReason, Rejection, Submitted};
use crate::app::effects::{
    AppError, DraftStart, Effect, Effects, MailView, MessageLabels, ModifyThreads, StepOps,
    ThreadMeta,
};
use crate::app::model::{
    AccountId, ActionNo, DraftId, DraftRecord, GmailDraftId, GmailMessageId, Identity, LabelId,
    Millis, OpKind, OutboxId, OutboxItem, Rev, SplitId, Thread, ThreadId, UndoAction, UndoEntryId,
};
use crate::app::usecases::{compose, handle_action};
use crate::infra::store::{
    AccountRecord, Db, MessageRecord, NewNotice, NewOp, NewOutbox, StoreError, WriteTx,
};

use super::drafts::{apply_update_fields, build_new_draft, draft_is_untouched, is_blank_html};
use super::events;
use super::writer_state::{
    CreateLabelOpPayloadRef, DraftOpPayloadRef, ModifyOpPayloadRef, SubOp, ThreadChangeRef,
    TrashSentOpPayload, WriterState,
};

pub(crate) fn apply_batch(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    batch: Vec<Submitted>,
) -> Result<(), StoreError> {
    let mut last_ack = tx.read().last_action()?;
    for item in &batch {
        if item.n > last_ack {
            state.staged_batch_ns.push(item.n);
        }
    }

    for item in batch {
        if item.n <= last_ack {
            continue;
        }
        last_ack = item.n;
        match item.action {
            Err(bad) => {
                tracing::warn!(n = item.n.0, kind = ?bad.kind, "refused unreadable action");
                state.staged_rejections.push(Rejection {
                    n: item.n,
                    message: "Couldn't do that because of a bug in Supermonkey".to_owned(),
                    reason: RejectReason::Other,
                });
            }
            Ok(action) => {
                let mark = state.effects_mark();
                let now = state.clock.now();
                let applied = tx.savepoint(|tx| {
                    let effects = handle_action(&EngineView(tx.read()), item.n, action, now)?;
                    execute_effects(tx, state, effects)?;
                    Ok::<(), AppError<StoreError>>(())
                });
                match applied {
                    Ok(()) => {}
                    Err(AppError::Refusal(refusal)) => {
                        state.truncate_staged(mark);
                        state.staged_rejections.push(Rejection {
                            n: item.n,
                            message: refusal.message,
                            reason: refusal.reason,
                        });
                    }
                    Err(AppError::Store(err)) => return Err(err),
                }
            }
        }
    }

    tx.set_last_action(last_ack)?;
    state.staged_ack = Some(last_ack);
    Ok(())
}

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

    fn identity(&self, account: AccountId) -> Result<Option<Identity>, StoreError> {
        Ok(self.0.account(account)?.map(AccountRecord::into_identity))
    }

    fn thread_sender_email(&self, thread: ThreadId) -> Result<Option<String>, StoreError> {
        Ok(self.0.thread_row(thread)?.map(|row| row.sender_email))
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
        Effect::SetMessageLabels {
            message,
            thread,
            labels,
        } => {
            tx.set_message_labels(message, &labels)?;
            tx.derive_thread(thread)?;
        }
        Effect::QueueTrashMessage {
            account,
            gmail_msg_id,
        } => {
            tx.queue_op(&NewOp {
                account,
                action: None,
                kind: OpKind::TrashMessage,
                draft_id: None,
                gmail_draft_id: None,
                payload: &TrashSentOpPayload { gmail_msg_id },
            })?;
        }
        Effect::CreateDraft(start) => create_draft(tx, state, *start)?,
        Effect::UpdateDraft {
            draft,
            fields,
            rev,
            now,
        } => update_draft(tx, state, *draft, *fields, rev, now)?,
        Effect::PutDraft(draft) => {
            tx.put_draft(&draft.as_write())?;
        }
        Effect::DiscardDraft {
            account,
            draft,
            gmail_draft_id,
            keep_upserts,
            delete_remote,
        } => {
            tx.delete_draft(&draft)?;
            if !keep_upserts {
                tx.delete_draft_upserts(account, &draft)?;
            }
            if delete_remote {
                queue_draft_op(
                    tx,
                    account,
                    OpKind::DraftDelete,
                    &draft,
                    gmail_draft_id.as_ref(),
                )?;
            }
        }
        Effect::DeleteDraft(draft) => tx.delete_draft(&draft)?,
        Effect::QueueDraftUpsert {
            account,
            draft,
            gmail_draft_id,
        } => queue_draft_upsert(tx, account, &draft, gmail_draft_id.as_ref())?,
        Effect::EnqueueSend {
            draft,
            send_after,
            undo,
        } => enqueue_send(tx, *draft, send_after, undo)?,
        Effect::UpdateOutbox(item) => tx.update_outbox(&item)?,
        Effect::DeleteOutbox(outbox) => tx.delete_outbox(outbox)?,
        Effect::DeleteUndo { account, entry } => tx.delete_undo(account, entry)?,
        Effect::DeleteUndoForOutbox { account, outbox } => {
            tx.delete_undo_for_outbox(account, outbox)?;
        }
        Effect::AddNotice {
            account,
            kind,
            message,
            draft,
            thread,
        } => {
            tx.add_notice(&NewNotice {
                account,
                kind,
                message: &message,
                draft: draft.as_ref(),
                thread,
            })?;
        }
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

fn queue_draft_op(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    kind: OpKind,
    draft: &DraftId,
    gmail_draft_id: Option<&GmailDraftId>,
) -> Result<(), StoreError> {
    tx.queue_op(&NewOp {
        account,
        action: None,
        kind,
        draft_id: Some(draft),
        gmail_draft_id,
        payload: &DraftOpPayloadRef {
            draft_id: draft,
            gmail_draft_id,
        },
    })?;
    Ok(())
}

fn queue_draft_upsert(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    draft: &DraftId,
    gmail_draft_id: Option<&GmailDraftId>,
) -> Result<(), StoreError> {
    tx.delete_draft_upserts(account, draft)?;
    queue_draft_op(tx, account, OpKind::DraftUpsert, draft, gmail_draft_id)
}

pub(crate) fn schedule_draft_upsert(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftRecord,
) -> Result<(), StoreError> {
    let needs_download = draft.needs_carried_download();
    queue_draft_upsert(
        tx,
        draft.account,
        &draft.id,
        draft.lifecycle.gmail_draft_id.as_ref(),
    )?;
    if needs_download {
        state.emit(events::Effect::EnsureDraftAttachments {
            account: draft.account,
            draft: draft.id,
        });
    }
    state.emit(events::Effect::KickOps(draft.account));
    Ok(())
}

fn create_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    start: DraftStart,
) -> Result<(), StoreError> {
    let account = start.account;
    let new_draft = build_new_draft(tx.read(), start)?;
    let needs_body = new_draft.lifecycle.waits_for.is_some();
    let thread = new_draft.thread;
    tx.put_draft(&new_draft.as_write())?;
    if needs_body && let Some(thread) = thread {
        state.emit(events::Effect::OpenConversation { account, thread });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "a draft update carries the record, the edited fields, their revision and the time"
)]
fn update_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    mut draft: DraftRecord,
    fields: DraftFields,
    rev: Rev,
    now: Millis,
) -> Result<(), StoreError> {
    apply_update_fields(&mut draft, fields, rev, now);
    tx.put_draft(&draft.as_write())?;
    let untouched = draft_is_untouched(&draft);
    execute_effects(tx, state, compose::after_draft_update(&draft, untouched))
}

fn enqueue_send(
    tx: &mut WriteTx<'_>,
    draft: DraftRecord,
    send_after: Millis,
    undo: UndoEntryId,
) -> Result<(), StoreError> {
    tx.put_draft(&draft.as_write())?;
    tx.delete_draft_upserts(draft.account, &draft.id)?;
    let account = draft.account;
    let outbox = tx.insert_outbox(NewOutbox {
        account,
        draft: draft.id,
        thread: draft.thread,
        send_after,
        gmail_draft_id: None,
    })?;
    tx.record_undo(undo, account, Some(outbox), &UndoAction::Send { outbox })?;
    Ok(())
}
