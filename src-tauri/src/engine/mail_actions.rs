use std::collections::HashMap;

use crate::db::{NewOp, UndoAction, WriteTx};
use crate::model::{
    AccountId, GmailMessageId, LabelId, OpKind, OutboxId, OutboxState, ThreadAction, ThreadChange,
    ThreadId, UndoEntryId,
};

use super::CoreError;
use super::core::require_account;
use super::events::Effect;
use super::ops_payload::{CreateLabelOpPayloadRef, ModifyOpPayloadRef, ThreadChangeRef};
use super::outbox::{OutboxEvent, apply_outbox_event_tx};
use super::writer_state::WriterState;

#[expect(
    clippy::too_many_lines,
    reason = "thread action plans per-thread label and snooze deltas, queues ops, and records undo atomically"
)]
pub(crate) fn apply_thread_action(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    threads: Vec<ThreadId>,
    action: &ThreadAction,
) -> Result<Option<UndoEntryId>, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let undoable = action.is_undoable();
    let mut changes = Vec::new();
    let mut any_op = false;

    for tid in threads {
        let Some((row_account, snooze_until)) = tx.read().thread_account_and_snooze(tid)? else {
            continue;
        };
        if row_account != account {
            continue;
        }
        let thread = tx.read().thread_facts(tid)?;
        let planned = action.plan(tid, &thread, snooze_until);
        if planned.change.is_noop() {
            continue;
        }

        let by_id: HashMap<_, _> = thread.messages().iter().map(|msg| (msg.id, msg)).collect();
        let mut changed_ids: Vec<&GmailMessageId> =
            Vec::with_capacity(planned.change.messages.len());
        for mc in &planned.change.messages {
            if let Some(msg) = by_id.get(&mc.message) {
                let labels = mc.apply(&msg.labels);
                tx.set_message_labels(msg.id, &labels)?;
                changed_ids.push(&msg.gmail_id);
            }
        }
        if planned.change.snooze_after != planned.change.snooze_before {
            tx.set_thread_snooze(tid, planned.change.snooze_after)?;
        }
        tx.derive_thread(tid)?;

        let gmail_msg_ids: Vec<&GmailMessageId> = if changed_ids.is_empty() {
            Vec::new()
        } else if planned.latest_only {
            changed_ids
        } else {
            let scope_ids: Vec<&GmailMessageId> = thread
                .messages()
                .iter()
                .filter(|msg| !msg.is_draft && (planned.includes_trashed || msg.is_live()))
                .map(|msg| &msg.gmail_id)
                .collect();
            if scope_ids.is_empty() {
                changed_ids
            } else {
                scope_ids
            }
        };

        if !gmail_msg_ids.is_empty() {
            let payload = ModifyOpPayloadRef {
                thread: tid,
                gmail_msg_ids: &gmail_msg_ids,
                add: &planned.add,
                remove: &planned.remove,
                revert: ThreadChangeRef {
                    thread: planned.change.thread,
                    messages: &planned.change.messages,
                    snooze_before: planned.change.snooze_before,
                    snooze_after: planned.change.snooze_after,
                },
            };
            tx.queue_op(&NewOp {
                account,
                kind: OpKind::Modify,
                draft_id: None,
                gmail_draft_id: None,
                payload: &payload,
            })?;
            any_op = true;
        }
        if undoable {
            changes.push(planned.change);
        }
    }

    let undo_id = if undoable && !changes.is_empty() {
        Some(tx.record_undo(account, None, &UndoAction::Mail { threads: changes })?)
    } else {
        None
    };
    if any_op {
        state.emit(Effect::KickOps(account));
    }
    state.emit(Effect::KickSnooze);
    state.emit(Effect::RefreshBadge);
    Ok(undo_id)
}

pub(crate) fn apply_create_label(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    id: &LabelId,
    name: &str,
) -> Result<(), CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::other("Label name cannot be empty"));
    }
    tx.create_local_label(account, id, trimmed)?;
    state.freshness.bump_labels(account);
    tx.queue_op(&NewOp {
        account,
        kind: OpKind::CreateLabel,
        draft_id: None,
        gmail_draft_id: None,
        payload: &CreateLabelOpPayloadRef {
            local_id: id,
            name: trimmed,
        },
    })?;
    state.emit(Effect::KickOps(account));
    Ok(())
}

pub(crate) fn apply_undo(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    entry: Option<UndoEntryId>,
) -> Result<bool, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let rec = match entry {
        Some(id) => tx.read().undo_entry(account, id)?,
        None => tx.read().latest_undo_entry(account)?,
    }
    .ok_or_else(|| CoreError::other("That change can no longer be undone"))?;
    tx.delete_undo(account, rec.id)?;
    match rec.action {
        UndoAction::Mail { threads } => {
            undo_modify(tx, state, account, threads)?;
            Ok(false)
        }
        UndoAction::Pin {
            pin_kind,
            value,
            previous,
        } => {
            let still_there = match previous {
                Some(split) => tx
                    .read()
                    .splits(account)?
                    .iter()
                    .any(|s| s.id == split)
                    .then_some(split),
                None => None,
            };
            if let Some(split) = still_there {
                tx.set_pin(account, pin_kind, &value, split)?;
            } else {
                tx.remove_pin(account, pin_kind, &value)?;
            }
            Ok(false)
        }
        UndoAction::Send { outbox } => undo_send(tx, state, outbox),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "undo modify reverts label changes grouped by delta and restores prior snooze timestamps"
)]
fn undo_modify(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
    changes: Vec<ThreadChange>,
) -> Result<(), CoreError> {
    let mut any_op = false;
    for change in changes {
        let Some((row_account, prev_before_undo)) =
            tx.read().thread_account_and_snooze(change.thread)?
        else {
            continue;
        };
        if row_account != account {
            continue;
        }
        let snooze_now = change.snooze_undone(prev_before_undo);
        let tid = change.thread;
        let thread = tx.read().thread_facts(tid)?;
        let by_id: HashMap<_, _> = thread.messages().iter().map(|m| (m.id, m)).collect();
        let mut revert_msgs = Vec::with_capacity(change.messages.len());

        for mc in change.messages {
            let Some(msg) = by_id.get(&mc.message) else {
                continue;
            };
            let Some(mut rev_mc) = mc.reverted(&msg.labels) else {
                continue;
            };
            let labels = rev_mc.apply(&msg.labels);
            tx.set_message_labels(msg.id, &labels)?;
            rev_mc.added.sort_by(|a, b| a.0.cmp(&b.0));
            rev_mc.removed.sort_by(|a, b| a.0.cmp(&b.0));
            revert_msgs.push(rev_mc);
        }
        tx.set_thread_snooze(tid, snooze_now)?;
        tx.derive_thread(tid)?;

        let mut by_delta: HashMap<(&[LabelId], &[LabelId]), Vec<&GmailMessageId>> = HashMap::new();
        for rev_mc in &revert_msgs {
            by_delta
                .entry((rev_mc.added.as_slice(), rev_mc.removed.as_slice()))
                .or_default()
                .push(&rev_mc.gmail_id);
        }

        for ((add, remove), gmail_msg_ids) in by_delta {
            let payload = ModifyOpPayloadRef {
                thread: tid,
                gmail_msg_ids: &gmail_msg_ids,
                add,
                remove,
                revert: ThreadChangeRef {
                    thread: tid,
                    messages: &revert_msgs,
                    snooze_before: prev_before_undo,
                    snooze_after: snooze_now,
                },
            };
            tx.queue_op(&NewOp {
                account,
                kind: OpKind::Modify,
                draft_id: None,
                gmail_draft_id: None,
                payload: &payload,
            })?;
            any_op = true;
        }
    }
    if any_op {
        state.emit(Effect::KickOps(account));
    }
    state.emit(Effect::KickSnooze);
    state.emit(Effect::RefreshBadge);
    Ok(())
}

fn undo_send(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
) -> Result<bool, CoreError> {
    let Some(row) = tx.read().outbox_row(outbox)? else {
        return Err(CoreError::other("That change can no longer be undone"));
    };
    let reopen = row.item.state == OutboxState::Waiting && !row.item.undo_requested;
    apply_outbox_event_tx(tx, state, outbox, OutboxEvent::UndoRequested)?;
    Ok(reopen)
}
