use crate::impl_::store::{NewNotice, NewOp, NewOutbox, StoreError, WriteTx};
use crate::spec::mail::{Thread, ThreadState};
use crate::spec::mailbox::{Answer, GmailChange, IfRefused, Mailbox, Refusal, Stop, Verdict};
use crate::spec::triage::ThreadChange;
use crate::spec::undo::UndoAction;
use crate::spec::vocabulary::{
    AccountId, ActionNo, DraftId, DraftRecord, GmailMessageId, Millis, NoticeKind, OpKind,
    OutboxId, OutboxItem, PinKind, SplitId, SystemLabel, ThreadId, UndoEntryId,
};

use super::actions::{into_message_facts, keep_cancelled_send_as_draft};
use super::events::Effect;
use super::writer_state::{
    ModifyOpPayloadRef, SubOp, ThreadChangeRef, TrashSentOpPayload, WriterState,
};

#[derive(Debug)]
pub(crate) enum Stopped {
    Refused(Refusal),
    Store(StoreError),
}

pub(crate) fn run(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    action: ActionNo,
    always_recheck: bool,
    script: impl FnOnce(&mut dyn Mailbox) -> Verdict,
) -> Result<(), Stopped> {
    run_as(tx, state, Some(action), always_recheck, script)
}

pub(crate) fn run_event(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    always_recheck: bool,
    script: impl FnOnce(&mut dyn Mailbox) -> Verdict,
) -> Result<(), StoreError> {
    match run_as(tx, state, None, always_recheck, script) {
        Ok(()) => Ok(()),
        Err(Stopped::Store(err)) => Err(err),
        Err(Stopped::Refused(_)) => {
            tracing::warn!("a rule for a background event refused");
            Ok(())
        }
    }
}

fn run_as(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    action: Option<ActionNo>,
    always_recheck: bool,
    script: impl FnOnce(&mut dyn Mailbox) -> Verdict,
) -> Result<(), Stopped> {
    let mut mail = TxMailbox {
        tx,
        state,
        action,
        failure: None,
        ops: Vec::new(),
        outbox: Vec::new(),
        snooze: always_recheck,
        badge: always_recheck,
    };
    match script(&mut mail) {
        Ok(()) => {
            mail.follow_up();
            Ok(())
        }
        Err(Stop::Refused(refusal)) => Err(Stopped::Refused(refusal)),
        Err(Stop::Broken) => Err(Stopped::Store(
            mail.failure
                .unwrap_or(StoreError::Invalid("a rule stopped without a store error")),
        )),
    }
}

struct TxMailbox<'a, 'tx> {
    tx: &'a mut WriteTx<'tx>,
    state: &'a mut WriterState,
    action: Option<ActionNo>,
    failure: Option<StoreError>,
    ops: Vec<AccountId>,
    outbox: Vec<AccountId>,
    snooze: bool,
    badge: bool,
}

impl TxMailbox<'_, '_> {
    fn answer<T>(&mut self, result: Result<T, StoreError>) -> Answer<T> {
        result.map_err(|err| {
            self.failure = Some(err);
            Stop::Broken
        })
    }

    fn wake_ops(&mut self, account: AccountId) {
        if !self.ops.contains(&account) {
            self.ops.push(account);
        }
    }

    fn wake_outbox(&mut self, account: AccountId) {
        if !self.outbox.contains(&account) {
            self.outbox.push(account);
        }
    }

    fn follow_up(self) {
        for account in self.ops {
            self.state.emit(Effect::KickOps(account));
        }
        for account in self.outbox {
            self.state.emit(Effect::KickOutbox(account));
        }
        if self.snooze {
            self.state.emit(Effect::KickSnooze);
        }
        if self.badge {
            self.state.emit(Effect::RefreshBadge);
        }
    }

    fn read_thread(
        &self,
        account: AccountId,
        id: ThreadId,
    ) -> Result<Option<ThreadState>, StoreError> {
        let Some(row) = self.tx.read().thread_row(id)? else {
            return Ok(None);
        };
        if row.account != account {
            return Ok(None);
        }
        let messages = self.tx.read().thread_messages(id)?;
        Ok(Some(ThreadState {
            id,
            thread: Thread::new(messages.into_iter().map(into_message_facts).collect()),
            snoozed_until: row.snooze_until,
        }))
    }

    fn write_labels(&mut self, now: &ThreadState, change: &ThreadChange) -> Result<(), StoreError> {
        for message in &change.messages {
            if let Some(current) = now
                .thread
                .messages()
                .iter()
                .find(|m| m.id == message.message)
            {
                self.tx
                    .set_message_labels(current.id, &message.apply(&current.labels))?;
            }
        }
        Ok(())
    }

    fn queue_modify(
        &mut self,
        account: AccountId,
        action: Option<ActionNo>,
        gmail: GmailChange<'_>,
        revert: &ThreadChange,
    ) -> Result<(), StoreError> {
        let gmail_msg_ids: Vec<&GmailMessageId> = gmail.messages.iter().collect();
        let restored = match gmail.if_refused {
            IfRefused::Revert => revert.messages.as_slice(),
            IfRefused::Keep => &[],
        };
        self.tx.queue_op(&NewOp {
            account,
            action,
            kind: OpKind::Modify,
            draft_id: None,
            gmail_draft_id: None,
            payload: &ModifyOpPayloadRef {
                thread: revert.thread,
                gmail_msg_ids: &gmail_msg_ids,
                add: gmail.add,
                remove: gmail.remove,
                revert: ThreadChangeRef {
                    thread: revert.thread,
                    messages: restored,
                    snooze_before: revert.snooze_before,
                    snooze_after: revert.snooze_after,
                },
            },
        })?;
        self.wake_ops(account);
        Ok(())
    }

    fn change(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        change: &ThreadChange,
        gmail: GmailChange<'_>,
    ) -> Result<(), StoreError> {
        self.write_labels(now, change)?;
        if change.snooze_after != change.snooze_before {
            self.tx
                .set_thread_snooze(change.thread, change.snooze_after)?;
        }
        self.tx.derive_thread(change.thread)?;
        if gmail.messages.is_empty() {
            return Ok(());
        }
        self.queue_modify(account, self.action, gmail, change)
    }

    fn revert(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        back: &ThreadChange,
        gmail: &[GmailChange<'_>],
    ) -> Result<(), StoreError> {
        self.write_labels(now, back)?;
        self.tx.set_thread_snooze(back.thread, back.snooze_after)?;
        self.tx.derive_thread(back.thread)?;
        for change in gmail {
            self.queue_modify(account, None, *change, back)?;
        }
        Ok(())
    }

    fn take(
        &mut self,
        account: AccountId,
        entry: UndoEntryId,
    ) -> Result<Option<UndoAction>, StoreError> {
        let Some(record) = self.tx.read().undo_entry(account, entry)? else {
            return Ok(None);
        };
        self.tx.delete_undo(account, entry)?;
        if matches!(record.action, UndoAction::Mail { .. }) {
            self.snooze = true;
            self.badge = true;
        }
        Ok(Some(record.action))
    }

    fn queue_send(
        &mut self,
        mut draft: DraftRecord,
        delay_ms: i64,
    ) -> Result<OutboxId, StoreError> {
        self.state.stage_sub(SubOp::DropComposer(draft.id.clone()));
        draft.lifecycle.keep();
        draft.lifecycle.gmail_change_skipped = false;
        self.tx.put_draft(&draft.as_write())?;
        self.tx.delete_draft_upserts(draft.account, &draft.id)?;
        let send_after = Millis(self.state.clock.now().0.saturating_add(delay_ms));
        let account = draft.account;
        let outbox = self.tx.insert_outbox(NewOutbox {
            account,
            draft: draft.id,
            thread: draft.thread,
            send_after,
            gmail_draft_id: None,
        })?;
        self.wake_outbox(account);
        Ok(outbox)
    }

    fn drop_sending(&mut self, sending: &OutboxItem) -> Result<(), StoreError> {
        self.tx.delete_outbox(sending.id)?;
        self.tx.delete_draft(&sending.draft)?;
        self.state
            .emit(Effect::RemoveDraftFiles(sending.draft.clone()));
        Ok(())
    }

    fn trash_sent(
        &mut self,
        sending: &OutboxItem,
        message: &GmailMessageId,
    ) -> Result<(), StoreError> {
        self.drop_sending(sending)?;
        if let Some(copy) = self.tx.read().message_by_gmail(sending.account, message)? {
            let labels = copy
                .labels
                .without(&[SystemLabel::Inbox.label_id()])
                .and(&[SystemLabel::Trash.label_id()]);
            self.tx.set_message_labels(copy.id, &labels)?;
            self.tx.derive_thread(copy.thread)?;
        }
        self.tx.queue_op(&NewOp {
            account: sending.account,
            action: None,
            kind: OpKind::TrashMessage,
            draft_id: None,
            gmail_draft_id: None,
            payload: &TrashSentOpPayload {
                gmail_msg_id: message.clone(),
            },
        })?;
        self.wake_ops(sending.account);
        self.badge = true;
        Ok(())
    }
}

impl Mailbox for TxMailbox<'_, '_> {
    fn has_account(&mut self, account: AccountId) -> Answer<bool> {
        let found = self.tx.read().account(account).map(|a| a.is_some());
        self.answer(found)
    }

    fn thread(&mut self, account: AccountId, id: ThreadId) -> Answer<Option<ThreadState>> {
        let found = self.read_thread(account, id);
        self.answer(found)
    }

    fn change_thread(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        change: &ThreadChange,
        gmail: GmailChange<'_>,
    ) -> Verdict {
        let done = self.change(account, now, change, gmail);
        self.answer(done)
    }

    fn revert_thread(
        &mut self,
        account: AccountId,
        now: &ThreadState,
        back: &ThreadChange,
        gmail: &[GmailChange<'_>],
    ) -> Verdict {
        let done = self.revert(account, now, back, gmail);
        self.answer(done)
    }

    fn notice(
        &mut self,
        account: AccountId,
        kind: NoticeKind,
        about: ThreadId,
        message: &str,
    ) -> Verdict {
        let done = self
            .tx
            .add_notice(&NewNotice {
                account,
                kind,
                message,
                draft: None,
                thread: Some(about),
            })
            .map(|_| ());
        self.answer(done)
    }

    fn offer_undo(&mut self, account: AccountId, undo: &UndoAction) -> Verdict {
        let outbox = match undo {
            UndoAction::Send { outbox } => Some(*outbox),
            UndoAction::Mail { .. } | UndoAction::Pin { .. } => None,
        };
        let done = match self.action {
            Some(action) => self
                .tx
                .record_undo(UndoEntryId(action.0), account, outbox, undo),
            None => Err(StoreError::Invalid("only a user action can be undone")),
        };
        self.answer(done)
    }

    fn take_undo(&mut self, account: AccountId, entry: UndoEntryId) -> Answer<Option<UndoAction>> {
        let taken = self.take(account, entry);
        self.answer(taken)
    }

    fn split_exists(&mut self, account: AccountId, split: SplitId) -> Answer<bool> {
        let found = self
            .tx
            .read()
            .splits(account)
            .map(|splits| splits.iter().any(|s| s.id == split));
        self.answer(found)
    }

    fn pin(&mut self, account: AccountId, kind: PinKind, value: &str, split: SplitId) -> Verdict {
        let done = self.tx.set_pin(account, kind, value, split).map(|_| ());
        self.answer(done)
    }

    fn unpin(&mut self, account: AccountId, kind: PinKind, value: &str) -> Verdict {
        let done = self.tx.remove_pin(account, kind, value);
        self.answer(done)
    }

    fn draft(&mut self, id: &DraftId) -> Answer<Option<DraftRecord>> {
        let found = self.tx.read().draft(id);
        self.answer(found)
    }

    fn send_later(&mut self, draft: DraftRecord, delay_ms: i64) -> Answer<OutboxId> {
        let queued = self.queue_send(draft, delay_ms);
        self.answer(queued)
    }

    fn sending(&mut self, id: OutboxId) -> Answer<Option<OutboxItem>> {
        let found = self.tx.read().outbox_row(id).map(|row| row.map(|r| r.item));
        self.answer(found)
    }

    fn save_sending(&mut self, sending: &OutboxItem) -> Verdict {
        let done = self.tx.update_outbox(sending);
        self.answer(done)
    }

    fn request_undo(&mut self, sending: &OutboxItem) -> Verdict {
        let done = self.tx.update_outbox(sending);
        self.wake_outbox(sending.account);
        self.answer(done)
    }

    fn return_to_drafts(&mut self, sending: &OutboxItem) -> Verdict {
        let done = self
            .tx
            .delete_outbox(sending.id)
            .and_then(|()| keep_cancelled_send_as_draft(self.tx, self.state, sending));
        self.answer(done)
    }

    fn trash_sent_copy(&mut self, sending: &OutboxItem, message: &GmailMessageId) -> Verdict {
        let done = self.trash_sent(sending, message);
        self.answer(done)
    }

    fn forget_sending(&mut self, sending: &OutboxItem) -> Verdict {
        let done = self.drop_sending(sending);
        self.answer(done)
    }

    fn end_undo_of(&mut self, sending: &OutboxItem) -> Verdict {
        let done = self.tx.delete_undo_for_outbox(sending.account, sending.id);
        self.answer(done)
    }

    fn sent_copy_arrived(&mut self, sending: &OutboxItem) -> Answer<bool> {
        Ok(sending.sent_message_id.as_ref().is_none_or(|message| {
            self.tx
                .read()
                .message_by_gmail(sending.account, message)
                .ok()
                .flatten()
                .is_some()
        }))
    }
}
