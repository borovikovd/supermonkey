use crate::impl_::query::Query;
use crate::impl_::store::{Db, NewNotice, NewOp, StoreError, UndoAction, WriteTx};
use crate::spec::contract::{
    Action, DraftSave, Intent, RejectReason, Rejection, Setting, SplitInfo, SubKey, Submitted,
    Triage,
};
use crate::spec::mail::MessageFacts;
use crate::spec::vocabulary::{
    AccountId, ActionNo, DraftId, LabelId, OpKind, OutboxId, PinKind, Split, SplitId, SubId,
    ThreadId, UndoEntryId,
};
use crate::spec::{sending, triage, undo};

use super::drafts::{
    CreateDraftArgs, apply_update_fields, build_new_draft, draft_is_untouched,
    has_carried_sources_needing_download,
};
use super::events::Effect;
use super::mailbox::{Stopped, run};
use super::writer_state::{CreateLabelOpPayloadRef, DraftOpPayloadRef, SubOp, WriterState};

#[derive(Debug)]
struct ActionReject {
    message: String,
    reason: RejectReason,
}

impl ActionReject {
    fn other(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            reason: RejectReason::Other,
        }
    }

    fn split_rule(split: SplitId, msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            reason: RejectReason::SplitRule { split },
        }
    }
}

enum StepErr {
    Reject(ActionReject),
    Store(StoreError),
}

impl From<StoreError> for StepErr {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl From<ActionReject> for StepErr {
    fn from(value: ActionReject) -> Self {
        Self::Reject(value)
    }
}

impl From<Stopped> for StepErr {
    fn from(value: Stopped) -> Self {
        match value {
            Stopped::Refused(refusal) => {
                let (message, reason) = refusal.into_parts();
                Self::Reject(ActionReject { message, reason })
            }
            Stopped::Store(err) => Self::Store(err),
        }
    }
}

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
                let res = tx.savepoint(|tx| apply_one(tx, state, item.n, action));
                match res {
                    Ok(()) => {}
                    Err(StepErr::Reject(rej)) => {
                        state.truncate_staged(mark);
                        state.staged_rejections.push(Rejection {
                            n: item.n,
                            message: rej.message,
                            reason: rej.reason,
                        });
                    }
                    Err(StepErr::Store(err)) => return Err(err),
                }
            }
        }
    }

    tx.set_last_action(last_ack)?;
    state.staged_ack = Some(last_ack);
    Ok(())
}

fn apply_one(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    n: ActionNo,
    action: Action,
) -> Result<(), StepErr> {
    match action {
        Action::Reset => apply_reset(tx, state),
        Action::Subscribe { sub, key } => apply_subscribe(tx, state, sub, key),
        Action::Unsubscribe { sub } => {
            state.stage_sub(SubOp::Unsubscribe(sub.clone()));
            state.emit(Effect::Unsubscribe(sub));
            Ok(())
        }
        Action::Triage(ask) => apply_triage(tx, state, n, ask),
        Action::Undo { account, entry } => Ok(run(tx, state, n, false, |mail| {
            undo::undo(mail, account, entry)
        })?),
        Action::CreateLabel {
            account,
            id,
            name,
            threads,
        } => apply_create_label(tx, state, n, account, id, &name, threads),
        Action::SaveDraft { draft, save } => apply_save_draft(tx, state, draft, save),
        Action::CloseComposer { draft } => apply_close_composer(tx, state, draft),
        Action::SendDraft { draft } => Ok(run(tx, state, n, false, |mail| {
            sending::send(mail, &draft)
        })?),
        Action::DiscardDraft { draft } => apply_discard_draft(tx, state, draft),
        Action::CloseToast { outbox } => Ok(run(tx, state, n, false, |mail| {
            sending::close_toast(mail, outbox)
        })?),
        Action::AckNotice { notice } => {
            tx.delete_notice(notice)?;
            Ok(())
        }
        Action::SetSetting(setting) => apply_setting(tx, state, setting),
        Action::Pin {
            account,
            kind,
            value,
            split,
        } => apply_pin(tx, state, n, account, kind, &value, split),
        Action::SaveSplits {
            account,
            splits,
            deleted,
        } => apply_save_splits(tx, account, splits, &deleted),
        Action::RemoveAccount { account } => apply_remove_account(tx, state, account),
        Action::MoreResults { sub } => {
            state.emit(Effect::MoreResults { sub });
            Ok(())
        }
    }
}

fn require_account(
    db: Db<'_>,
    account: AccountId,
) -> Result<crate::impl_::store::AccountRecord, StepErr> {
    db.account(account)?
        .ok_or_else(|| ActionReject::other("That account is no longer in Supermonkey").into())
}

fn apply_reset(tx: &mut WriteTx<'_>, state: &mut WriterState) -> Result<(), StepErr> {
    state.stage_sub(SubOp::Reset);
    state.emit(Effect::ResetSubs);
    let accounts = tx.read().accounts()?;
    for acct in accounts {
        let drafts = tx.read().drafts_for_account(acct.id)?;
        for mut draft in drafts {
            if draft.in_outbox || draft.lifecycle.is_kept() {
                continue;
            }
            if draft_is_untouched(&draft) {
                discard_draft_record(tx, state, draft)?;
            } else {
                draft.lifecycle.keep();
                tx.put_draft(&draft.as_write())?;
            }
        }
    }
    Ok(())
}

fn apply_subscribe(
    tx: &WriteTx<'_>,
    state: &mut WriterState,
    sub: SubId,
    key: SubKey,
) -> Result<(), StepErr> {
    match &key {
        SubKey::Conversation { thread, .. } => {
            if let Some(row) = tx.read().thread_row(*thread)? {
                state.emit(Effect::OpenConversation {
                    account: row.account,
                    thread: *thread,
                });
            }
        }
        SubKey::List { account, view } if view.has_gmail_listing() => {
            state.emit(Effect::SubscribeList {
                sub: sub.clone(),
                account: *account,
                key: key.clone(),
            });
        }
        SubKey::Search { account, .. } => {
            state.emit(Effect::SubscribeList {
                sub: sub.clone(),
                account: *account,
                key: key.clone(),
            });
        }
        SubKey::Composer { draft } => {
            if let Some(rec) = tx.read().draft(draft)? {
                if rec.lifecycle.waits_for.is_some()
                    && let Some(thread) = rec.thread
                {
                    state.emit(Effect::OpenConversation {
                        account: rec.account,
                        thread,
                    });
                }
                if has_carried_sources_needing_download(&rec) {
                    state.emit(Effect::EnsureDraftAttachments {
                        account: rec.account,
                        draft: rec.id,
                    });
                }
            }
        }
        SubKey::App | SubKey::Account { .. } | SubKey::List { .. } => {}
    }
    state.stage_sub(SubOp::Subscribe(sub, key));
    Ok(())
}

fn apply_triage(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    n: ActionNo,
    ask: Triage,
) -> Result<(), StepErr> {
    Ok(run(tx, state, n, true, |mail| triage::change(mail, ask))?)
}

#[expect(
    clippy::too_many_arguments,
    reason = "create label command unpacks action fields with writer transaction and state"
)]
fn apply_create_label(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    n: ActionNo,
    account: AccountId,
    id: LabelId,
    name: &str,
    threads: Vec<ThreadId>,
) -> Result<(), StepErr> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ActionReject::other("Label name cannot be empty").into());
    }
    tx.create_local_label(account, &id, trimmed)?;
    state.freshness.bump_labels(account);
    tx.queue_op(&NewOp {
        account,
        action: Some(n),
        kind: OpKind::CreateLabel,
        draft_id: None,
        gmail_draft_id: None,
        payload: &CreateLabelOpPayloadRef {
            local_id: &id,
            name: trimmed,
        },
    })?;
    state.emit(Effect::KickOps(account));
    if threads.is_empty() {
        return Ok(());
    }
    let intent = Intent::Label { label: id };
    apply_triage(
        tx,
        state,
        n,
        Triage {
            account,
            threads,
            intent,
        },
    )
}

fn apply_save_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
    save: DraftSave,
) -> Result<(), StepErr> {
    match save {
        DraftSave::Create {
            account,
            kind,
            reply_all,
            thread,
            target,
            started_on_latest,
        } => {
            let _acct = require_account(tx.read(), account)?;
            if tx.read().draft(&draft)?.is_some() {
                return Ok(());
            }
            let new_draft = build_new_draft(
                tx.read(),
                CreateDraftArgs {
                    id: draft,
                    account,
                    kind,
                    reply_all,
                    thread,
                    target,
                    started_on_latest,
                    now: state.clock.now(),
                },
            )?;
            let needs_body = new_draft.lifecycle.waits_for.is_some();
            let tid = new_draft.thread;
            tx.put_draft(&new_draft.as_write())?;
            if needs_body && let Some(thread) = tid {
                state.emit(Effect::OpenConversation { account, thread });
            }
        }
        DraftSave::Update { fields, rev } => {
            let Some(mut rec) = tx.read().draft(&draft)? else {
                return Ok(());
            };
            if rec.in_outbox {
                return Ok(());
            }
            apply_update_fields(&mut rec, fields, rev, state.clock.now());
            tx.put_draft(&rec.as_write())?;
            let untouched = draft_is_untouched(&rec);
            if (!untouched || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
                schedule_draft_upsert(tx, state, rec)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn schedule_draft_upsert(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: crate::impl_::store::DraftRecord,
) -> Result<(), StoreError> {
    let needs_download = has_carried_sources_needing_download(&draft);
    tx.delete_draft_upserts(draft.account, &draft.id)?;
    tx.queue_op(&NewOp {
        account: draft.account,
        action: None,
        kind: OpKind::DraftUpsert,
        draft_id: Some(&draft.id),
        gmail_draft_id: draft.lifecycle.gmail_draft_id.as_ref(),
        payload: &DraftOpPayloadRef {
            draft_id: &draft.id,
            gmail_draft_id: draft.lifecycle.gmail_draft_id.as_ref(),
        },
    })?;
    if needs_download {
        state.emit(Effect::EnsureDraftAttachments {
            account: draft.account,
            draft: draft.id,
        });
    }
    state.emit(Effect::KickOps(draft.account));
    Ok(())
}

fn apply_close_composer(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), StepErr> {
    let rec = tx.read().draft(&draft)?;
    state.stage_sub(SubOp::DropComposer(draft));
    let Some(mut rec) = rec else {
        return Ok(());
    };
    if rec.in_outbox {
        return Ok(());
    }
    if draft_is_untouched(&rec) {
        discard_draft_record(tx, state, rec)?;
        return Ok(());
    }
    let reload_remote = rec.lifecycle.take_gmail_change_skipped();
    rec.lifecycle.keep();
    tx.put_draft(&rec.as_write())?;
    if reload_remote && let Some(gid) = rec.lifecycle.gmail_draft_id {
        state.emit(Effect::ReloadDraftFromGmail {
            account: rec.account,
            draft: rec.id,
            gmail_draft_id: gid,
        });
    }
    Ok(())
}

fn apply_discard_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), StepErr> {
    let rec = tx.read().draft(&draft)?;
    state.stage_sub(SubOp::DropComposer(draft));
    let Some(rec) = rec else {
        return Ok(());
    };
    if rec.in_outbox {
        return Ok(());
    }
    discard_draft_record(tx, state, rec)?;
    Ok(())
}

fn discard_draft_record(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    rec: crate::impl_::store::DraftRecord,
) -> Result<(), StoreError> {
    tx.delete_draft(&rec.id)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    if rec.lifecycle.gmail_draft_id.is_some() || rec.lifecycle.gmail_create_sent {
        tx.queue_op(&NewOp {
            account: rec.account,
            action: None,
            kind: OpKind::DraftDelete,
            draft_id: Some(&rec.id),
            gmail_draft_id: rec.lifecycle.gmail_draft_id.as_ref(),
            payload: &DraftOpPayloadRef {
                draft_id: &rec.id,
                gmail_draft_id: rec.lifecycle.gmail_draft_id.as_ref(),
            },
        })?;
        state.emit(Effect::KickOps(rec.account));
    }
    state.emit(Effect::RemoveDraftFiles(rec.id));
    Ok(())
}

fn apply_setting(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    setting: Setting,
) -> Result<(), StepErr> {
    match setting {
        Setting::RemoteImages { on } => {
            tx.set_setting(None, crate::spec::vocabulary::SettingKey::RemoteImages, on)?;
        }
        Setting::Muted { account, on } => {
            let _acct = require_account(tx.read(), account)?;
            tx.set_setting(
                Some(account),
                crate::spec::vocabulary::SettingKey::Muted,
                on,
            )?;
            state.emit(Effect::RefreshBadge);
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "pin command unpacks action fields with writer transaction and state"
)]
fn apply_pin(
    tx: &mut WriteTx<'_>,
    _state: &mut WriterState,
    n: ActionNo,
    account: AccountId,
    kind: PinKind,
    value: &str,
    split: SplitId,
) -> Result<(), StepErr> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = value.trim();
    let normalized = match kind {
        PinKind::Sender | PinKind::Domain => trimmed.to_ascii_lowercase(),
        PinKind::Label => trimmed.to_owned(),
    };
    let prev = tx.set_pin(account, kind, &normalized, split)?;
    tx.record_undo(
        UndoEntryId(n.0),
        account,
        None,
        &UndoAction::Pin {
            pin_kind: kind,
            value: normalized,
            previous: prev,
        },
    )?;
    Ok(())
}

fn apply_save_splits(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    splits: Vec<SplitInfo>,
    deleted: &[SplitId],
) -> Result<(), StepErr> {
    let _acct = require_account(tx.read(), account)?;
    let mut converted = Vec::with_capacity(splits.len());
    for (idx, s) in splits.into_iter().enumerate() {
        if s.kind == crate::spec::vocabulary::SplitKind::Custom
            && !s.query.trim().is_empty()
            && let Err(err) = Query::parse_rule(&s.query)
        {
            return Err(ActionReject::split_rule(s.id, err.to_string()).into());
        }
        converted.push(Split {
            id: s.id,
            name: s.name,
            kind: s.kind,
            position: i32::try_from(idx).unwrap_or(i32::MAX),
            query: s.query,
            enabled: s.enabled,
            hide_when_empty: s.hide_when_empty,
        });
    }
    tx.save_splits(account, &converted, deleted)?;
    Ok(())
}

fn apply_remove_account(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
) -> Result<(), StepErr> {
    let Some(acct) = tx.read().account(account)? else {
        return Ok(());
    };
    let drafts = tx.read().drafts_for_account(account)?;
    let outbox_rows = tx.read().outbox_for_account(account)?;
    for d in drafts {
        state.stage_sub(SubOp::DropComposer(d.id.clone()));
        state.emit(Effect::RemoveDraftFiles(d.id));
    }
    for o in outbox_rows {
        state.emit(Effect::RemoveDraftFiles(o.item.draft));
    }
    let files = tx.read().attachment_files(account)?;
    if !files.is_empty() {
        state.emit(Effect::RemoveAttachmentFiles(files));
    }
    state.stage_sub(SubOp::StopSearching(account));
    state.freshness.clear_account(account);
    tx.remove_account(account)?;
    state.emit(Effect::RemoveAccount {
        account,
        email: acct.email,
    });
    state.emit(Effect::RefreshBadge);
    state.emit(Effect::KickSnooze);
    Ok(())
}

pub(crate) fn keep_cancelled_send_as_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    item: &crate::impl_::store::OutboxItem,
) -> Result<(), StoreError> {
    let Some(mut draft) = tx.read().draft(&item.draft)? else {
        return Ok(());
    };
    draft.lifecycle.keep();
    tx.put_draft(&draft.as_write())?;
    if item.gmail_draft_id.is_none() {
        schedule_draft_upsert(tx, state, draft)?;
    }
    Ok(())
}

pub(crate) fn restore_draft_from_outbox(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
    notice: Option<&crate::spec::outbox::OutboxNotice>,
) -> Result<(), StoreError> {
    let Some(rec) = tx.read().outbox_row(outbox)? else {
        return Ok(());
    };
    tx.delete_undo_for_outbox(rec.item.account, outbox)?;
    tx.delete_outbox(outbox)?;
    keep_cancelled_send_as_draft(tx, state, &rec.item)?;
    if let Some(n) = notice {
        let (kind, msg) = match n {
            crate::spec::outbox::OutboxNotice::Undone => {
                (crate::spec::vocabulary::NoticeKind::SendUndone, "")
            }
            crate::spec::outbox::OutboxNotice::Failed(m) => {
                (crate::spec::vocabulary::NoticeKind::SendFailed, m.as_str())
            }
        };
        tx.add_notice(&NewNotice {
            account: rec.item.account,
            kind,
            message: msg,
            draft: Some(&rec.item.draft),
            thread: rec.item.thread,
        })?;
    }
    Ok(())
}

#[must_use]
pub(crate) fn into_message_facts(rec: crate::impl_::store::MessageRecord) -> MessageFacts {
    MessageFacts {
        id: rec.id,
        gmail_id: rec.gmail_id,
        date: rec.date,
        from: rec.from,
        to: rec.to,
        cc: rec.cc,
        bcc: rec.bcc,
        reply_to: rec.reply_to,
        subject: rec.subject,
        snippet: rec.snippet,
        message_id_hdr: rec.message_id_hdr,
        in_reply_to: rec.in_reply_to,
        references: rec.references,
        is_list: rec.is_list,
        is_draft: rec.is_draft,
        has_attachments: rec.has_attachments,
        labels: rec.labels,
    }
}
