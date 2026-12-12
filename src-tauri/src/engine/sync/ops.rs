use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::db::{NewNotice, OpRecord, ReadPool, StoreError, WriteTx};
use crate::gmail::{Backoff, Format, Gmail, GmailError, Outcome, Priority as GmailPriority};
use crate::model::{AccountId, LabelId, OpId, OpKind, OpQueue, SystemLabel, ThreadChange};

use super::super::events::Effect;
use super::super::runtime::{Kick, KickGuard, WaitOutcome};
use super::super::writer_state::{
    CreateLabelOpPayload, LandedOp, ModifyOpPayload, TrashSentOpPayload,
};
use super::drafts::execute_draft_op;
use super::worker::AccountSlot;

pub(super) enum OpOutcome {
    Done,
    Retry(GmailError),
    AuthFailed,
}

pub(super) async fn wait_kick(
    kick: &Kick,
    slot: &AccountSlot,
    wait: &mut Option<Duration>,
    cancel: &CancellationToken,
) -> Option<Option<KickGuard>> {
    if let Some(dur) = wait.take() {
        let (outcome, guard) = kick
            .wait_timeout(&slot.env.clock, dur, &slot.env.activity, cancel)
            .await;
        if outcome == WaitOutcome::Cancelled {
            return None;
        }
        Some(guard)
    } else {
        kick.wait(&slot.env.activity, cancel).await.map(Some)
    }
}

pub(super) async fn apply_worker_outcome(
    slot: &Arc<AccountSlot>,
    grant_gen: u64,
    outcome: OpOutcome,
    backoff: &mut Backoff,
    wait: &mut Option<Duration>,
) -> bool {
    match outcome {
        OpOutcome::Done => {
            backoff.reset();
            slot.report_success(grant_gen).await;
            true
        }
        OpOutcome::Retry(err) => {
            *wait = slot.handle_gmail_error(grant_gen, &err, backoff).await;
            false
        }
        OpOutcome::AuthFailed => {
            slot.mark_auth_failed(grant_gen).await;
            false
        }
    }
}

pub(crate) async fn run_op_worker(
    slot: Arc<AccountSlot>,
    queue: OpQueue,
    cancel: CancellationToken,
) {
    let mut backoff = Backoff::new();
    let mut wait: Option<Duration> = None;

    loop {
        if cancel.is_cancelled() {
            return;
        }
        let kick = match queue {
            OpQueue::Mail => &slot.mail_ops_kick,
            OpQueue::Drafts => &slot.draft_ops_kick,
        };
        let Some(guard) = wait_kick(kick, &slot, &mut wait, &cancel).await else {
            return;
        };

        loop {
            if cancel.is_cancelled() {
                drop(guard);
                return;
            }
            let acct = slot.account;
            let Some(op) = slot
                .env
                .pool
                .read(move |db| db.next_op(acct, queue))
                .await
                .ok()
                .flatten()
            else {
                backoff.reset();
                break;
            };
            if !slot.is_online() {
                break;
            }
            let Some((grant_gen, gmail)) = slot.gmail() else {
                break;
            };
            let Some(outcome) = cancel
                .run_until_cancelled(async {
                    match queue {
                        OpQueue::Mail => execute_mail_op(&slot, &gmail, &op).await,
                        OpQueue::Drafts => execute_draft_op(&slot, &gmail, &op).await,
                    }
                })
                .await
            else {
                drop(guard);
                return;
            };
            if !apply_worker_outcome(&slot, grant_gen, outcome, &mut backoff, &mut wait).await {
                break;
            }
        }
        drop(guard);
    }
}

pub(super) async fn classify_error(slot: &AccountSlot, op_id: OpId, err: GmailError) -> OpOutcome {
    if err.is_auth_failed() {
        return OpOutcome::AuthFailed;
    }
    if err.is_transient() {
        return OpOutcome::Retry(err);
    }
    delete_op_now(slot, op_id).await;
    OpOutcome::Done
}

pub(super) async fn delete_op_now(slot: &AccountSlot, op_id: OpId) {
    let acct = slot.account;
    slot.write_sync("delete completed op", move |tx, _| {
        tx.delete_op(op_id, acct)
    })
    .await;
}

async fn execute_mail_op(slot: &AccountSlot, gmail: &Gmail, op: &OpRecord) -> OpOutcome {
    match op.kind {
        OpKind::Modify => execute_modify_op(slot, gmail, op).await,
        OpKind::CreateLabel => execute_create_label_op(slot, gmail, op).await,
        OpKind::TrashMessage => execute_trash_op(slot, gmail, op).await,
        OpKind::DraftUpsert | OpKind::DraftDelete => {
            delete_op_now(slot, op.id).await;
            OpOutcome::Done
        }
    }
}

async fn execute_modify_op(slot: &AccountSlot, gmail: &Gmail, op: &OpRecord) -> OpOutcome {
    let Ok(payload) = op.parse_payload::<ModifyOpPayload>() else {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    };
    let Some((add_wire, remove_wire)) =
        resolve_wire_labels(&slot.env.pool, slot.account, &payload.add, &payload.remove).await
    else {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    };
    if payload.gmail_msg_ids.is_empty() || (add_wire.is_empty() && remove_wire.is_empty()) {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    }

    match gmail
        .batch_modify(
            &payload.gmail_msg_ids,
            &add_wire,
            &remove_wire,
            GmailPriority::P1,
        )
        .await
    {
        Ok(()) => {
            finish_modify_success(slot, op.id, payload).await;
            OpOutcome::Done
        }
        Err(err) if err.outcome == Outcome::NotFound => {
            recover_modify_not_found(slot, gmail, op, payload, &add_wire, &remove_wire).await
        }
        Err(err) if err.is_transient() => OpOutcome::Retry(err),
        Err(err) if err.is_auth_failed() => OpOutcome::AuthFailed,
        Err(err) => {
            revert_rejected_modify(slot, op.id, payload, &err.detail).await;
            OpOutcome::Done
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::cognitive_complexity,
    reason = "probes each message individually on 404, prunes deleted messages, and retries batchModify on survivors"
)]
async fn recover_modify_not_found(
    slot: &AccountSlot,
    gmail: &Gmail,
    op: &OpRecord,
    mut payload: ModifyOpPayload,
    add_wire: &[LabelId],
    remove_wire: &[LabelId],
) -> OpOutcome {
    let mut survivors = Vec::new();
    let mut missing = Vec::new();
    for gid in std::mem::take(&mut payload.gmail_msg_ids) {
        match gmail
            .get_message(&gid, Format::Minimal, GmailPriority::P1)
            .await
        {
            Err(err) if err.outcome == Outcome::NotFound => missing.push(gid),
            Err(err) if err.is_transient() => return OpOutcome::Retry(err),
            Err(err) if err.is_auth_failed() => return OpOutcome::AuthFailed,
            Ok(_) | Err(_) => survivors.push(gid),
        }
    }

    if !missing.is_empty() {
        let acct = slot.account;
        slot.write_sync(
            "prune missing messages after 404 probe",
            move |tx, state| {
                for gid in &missing {
                    if let Some(msg) = tx.read().message_by_gmail(acct, gid)? {
                        tx.delete_message(msg.id)?;
                    }
                }
                state.emit(Effect::RefreshBadge);
                Ok(())
            },
        )
        .await;
    }

    if survivors.is_empty() {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    }

    payload.gmail_msg_ids = survivors;
    match gmail
        .batch_modify(
            &payload.gmail_msg_ids,
            add_wire,
            remove_wire,
            GmailPriority::P1,
        )
        .await
    {
        Ok(()) => {
            finish_modify_success(slot, op.id, payload).await;
            OpOutcome::Done
        }
        Err(err) if err.is_transient() => OpOutcome::Retry(err),
        Err(err) if err.is_auth_failed() => OpOutcome::AuthFailed,
        Err(err) => {
            revert_rejected_modify(slot, op.id, payload, &err.detail).await;
            OpOutcome::Done
        }
    }
}

async fn finish_modify_success(slot: &AccountSlot, op_id: OpId, payload: ModifyOpPayload) {
    let acct = slot.account;
    slot.write_sync("record completed modify op", move |tx, state| {
        let rev = tx.stamp();
        tx.delete_op(op_id, acct)?;
        state.freshness.record_landed(
            acct,
            LandedOp {
                gmail_msg_ids: payload.gmail_msg_ids,
                add: payload.add,
                remove: payload.remove,
                at_rev: rev,
                min_history_id: None,
            },
        );
        Ok(())
    })
    .await;
}

async fn revert_rejected_modify(
    slot: &AccountSlot,
    op_id: OpId,
    payload: ModifyOpPayload,
    reason: &str,
) {
    let acct = slot.account;
    let msg = format!("Couldn't save that change to Gmail: {reason}");
    slot.write_sync("revert rejected modify op", move |tx, state| {
        tx.delete_op(op_id, acct)?;
        revert_thread_change(tx, acct, payload.revert)?;
        tx.add_notice(&NewNotice {
            account: acct,
            kind: crate::model::NoticeKind::Rejected,
            message: &msg,
            draft: None,
            thread: Some(payload.thread),
        })?;
        state.emit(Effect::KickSnooze);
        state.emit(Effect::RefreshBadge);
        Ok(())
    })
    .await;
}

fn revert_thread_change(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    change: ThreadChange,
) -> Result<(), StoreError> {
    let Some(row) = tx.read().thread_row(change.thread)? else {
        return Ok(());
    };
    if row.account != account {
        return Ok(());
    }
    let tid = change.thread;
    let snooze_after = change.snooze_undone(row.snooze_until);
    let msgs = tx.read().thread_messages(tid)?;
    let by_id: HashMap<_, _> = msgs.iter().map(|m| (m.id, m)).collect();
    for mc in change.messages {
        if let Some(msg) = by_id.get(&mc.message)
            && let Some(rev) = mc.reverted(&msg.labels)
        {
            let next = rev.apply(&msg.labels);
            tx.set_message_labels(msg.id, &next)?;
        }
    }
    tx.set_thread_snooze(tid, snooze_after)?;
    tx.derive_thread(tid)?;
    Ok(())
}

async fn resolve_wire_labels(
    pool: &Arc<ReadPool>,
    account: AccountId,
    add: &[LabelId],
    remove: &[LabelId],
) -> Option<(Vec<LabelId>, Vec<LabelId>)> {
    let labels = pool.read(move |db| db.labels(account)).await.ok()?;
    let map: HashMap<LabelId, Option<LabelId>> =
        labels.into_iter().map(|l| (l.id, l.gmail_id)).collect();
    let translate = |list: &[LabelId]| -> Vec<LabelId> {
        list.iter()
            .filter_map(|id| {
                if SystemLabel::is_system_id(id.as_str()) {
                    Some(id.clone())
                } else {
                    map.get(id).and_then(Clone::clone)
                }
            })
            .collect()
    };
    Some((translate(add), translate(remove)))
}

async fn execute_create_label_op(slot: &AccountSlot, gmail: &Gmail, op: &OpRecord) -> OpOutcome {
    let Ok(payload) = op.parse_payload::<CreateLabelOpPayload>() else {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    };
    let created = match gmail.create_label(&payload.name, GmailPriority::P1).await {
        Ok(lbl) => Ok(lbl),
        Err(err) if err.outcome == Outcome::Conflict => {
            match gmail.list_labels(GmailPriority::P1).await {
                Ok(all) => all
                    .into_iter()
                    .find(|l| l.name.eq_ignore_ascii_case(&payload.name))
                    .ok_or(err),
                Err(list_err) => Err(list_err),
            }
        }
        Err(err) => Err(err),
    };

    let acct = slot.account;
    let op_id = op.id;
    let local_id = payload.local_id;
    match created {
        Ok(lbl) => {
            slot.write_sync("assign Gmail label id", move |tx, state| {
                tx.delete_op(op_id, acct)?;
                if let Some(merged_into) =
                    tx.assign_gmail_label(acct, &local_id, &lbl.id, &lbl.name)?
                {
                    rewrite_queued_ops_label(tx, acct, &local_id, &merged_into)?;
                }
                state.freshness.bump_labels(acct);
                Ok(())
            })
            .await;
            OpOutcome::Done
        }
        Err(err) if err.is_transient() => OpOutcome::Retry(err),
        Err(err) if err.is_auth_failed() => OpOutcome::AuthFailed,
        Err(err) => {
            let msg = format!("Couldn't create label {}: {}", payload.name, err.detail);
            slot.write_sync("roll back failed label creation", move |tx, state| {
                tx.delete_op(op_id, acct)?;
                rollback_failed_label(tx, acct, &local_id)?;
                tx.add_notice(&NewNotice {
                    account: acct,
                    kind: crate::model::NoticeKind::Rejected,
                    message: &msg,
                    draft: None,
                    thread: None,
                })?;
                state.freshness.bump_labels(acct);
                Ok(())
            })
            .await;
            OpOutcome::Done
        }
    }
}

fn rewrite_queued_ops_label(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    from: &LabelId,
    to: &LabelId,
) -> Result<(), StoreError> {
    for op in tx.read().all_ops(account)? {
        if op.kind != OpKind::Modify {
            continue;
        }
        let Ok(mut payload) = op.parse_payload::<ModifyOpPayload>() else {
            continue;
        };
        let mut changed = false;
        for l in payload.add.iter_mut().chain(payload.remove.iter_mut()) {
            if l == from {
                *l = to.clone();
                changed = true;
            }
        }
        if changed {
            tx.update_op_payload(op.id, account, &payload)?;
        }
    }
    Ok(())
}

fn rollback_failed_label(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    local_id: &LabelId,
) -> Result<(), StoreError> {
    for op in tx.read().all_ops(account)? {
        if op.kind != OpKind::Modify {
            continue;
        }
        let Ok(mut payload) = op.parse_payload::<ModifyOpPayload>() else {
            continue;
        };
        let had = payload.add.iter().any(|l| l == local_id)
            || payload.remove.iter().any(|l| l == local_id);
        if had {
            payload.add.retain(|l| l != local_id);
            payload.remove.retain(|l| l != local_id);
            if payload.add.is_empty() && payload.remove.is_empty() {
                tx.delete_op(op.id, account)?;
            } else {
                tx.update_op_payload(op.id, account, &payload)?;
            }
            if let Some(row) = tx.read().thread_row(payload.thread)?
                && row.account == account
            {
                for msg in tx.read().thread_messages(payload.thread)? {
                    if msg.labels.contains(local_id.as_str()) {
                        let next = msg.labels.without(std::slice::from_ref(local_id));
                        tx.set_message_labels(msg.id, &next)?;
                    }
                }
                tx.derive_thread(payload.thread)?;
            }
        }
    }
    tx.delete_label(account, local_id)?;
    Ok(())
}

async fn execute_trash_op(slot: &AccountSlot, gmail: &Gmail, op: &OpRecord) -> OpOutcome {
    let Ok(payload) = op.parse_payload::<TrashSentOpPayload>() else {
        delete_op_now(slot, op.id).await;
        return OpOutcome::Done;
    };
    match gmail
        .trash_message(&payload.gmail_msg_id, GmailPriority::P1)
        .await
    {
        Ok(_) => {
            delete_op_now(slot, op.id).await;
            OpOutcome::Done
        }
        Err(err) if err.outcome == Outcome::NotFound => {
            delete_op_now(slot, op.id).await;
            OpOutcome::Done
        }
        Err(err) => classify_error(slot, op.id, err).await,
    }
}
