use crate::db::{DraftAttachmentItem, DraftRecord, NewOp, StoreError, WriteTx};
use crate::model::ipc::{DraftAttachment, DraftSave};
use crate::model::{DraftId, OpKind, OutboxId, UndoEntryId};

use super::CoreError;
use super::core::require_account;
use super::drafts::{
    CreateDraftArgs, apply_update_fields, build_new_draft, draft_is_untouched,
    has_carried_sources_needing_download, validate_sendable,
};
use super::events::Effect;
use super::ops_payload::DraftOpPayloadRef;
use super::outbox::{OutboxEvent, apply_outbox_event_tx, enqueue_outbox_send};
use super::writer_state::WriterState;

pub(crate) fn sweep_untouched_drafts(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
) -> Result<(), StoreError> {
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
                tx.put_draft(&draft)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_save_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
    save: DraftSave,
) -> Result<(), CoreError> {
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
            tx.put_draft(&new_draft)?;
            if needs_body && let Some(thread) = tid {
                state.emit(Effect::OpenConversation { account, thread });
            }
        }
        DraftSave::Update {
            fields,
            seen_attachments,
        } => {
            let Some(mut rec) = tx.read().draft(&draft)? else {
                return Ok(());
            };
            if rec.in_outbox {
                return Ok(());
            }
            let removed_paths =
                apply_update_fields(&mut rec, fields, &seen_attachments, state.clock.now());
            tx.put_draft(&rec)?;
            if !removed_paths.is_empty() {
                state.emit(Effect::RemoveDraftFilePaths {
                    draft: rec.id.clone(),
                    paths: removed_paths,
                });
            }
            let untouched = draft_is_untouched(&rec);
            if (!untouched || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
                schedule_draft_upsert(tx, state, rec)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_add_attachment(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: &DraftId,
    item: DraftAttachmentItem,
) -> Result<Option<DraftAttachment>, CoreError> {
    let Some(mut rec) = tx.read().draft(draft)? else {
        return Ok(None);
    };
    if rec.in_outbox {
        return Ok(None);
    }
    let out = DraftAttachment {
        id: item.id.clone(),
        filename: item.filename.clone(),
        mime_type: item.mime_type.clone(),
        size: item.size,
    };
    rec.attachments.push(item);
    rec.updated_at = state.clock.now();
    rec.lifecycle.gmail_change_skipped = false;
    tx.put_draft(&rec)?;
    if (!draft_is_untouched(&rec) || rec.lifecycle.is_kept()) && rec.lifecycle.waits_for.is_none() {
        schedule_draft_upsert(tx, state, rec)?;
    }
    Ok(Some(out))
}

pub(crate) fn schedule_draft_upsert(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftRecord,
) -> Result<(), StoreError> {
    let needs_download = has_carried_sources_needing_download(&draft);
    tx.delete_draft_upserts(draft.account, &draft.id)?;
    tx.queue_op(&NewOp {
        account: draft.account,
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

pub(crate) fn apply_close_composer(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), CoreError> {
    let rec = tx.read().draft(&draft)?;
    state.drop_open_draft(draft);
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
    tx.put_draft(&rec)?;
    if reload_remote && let Some(gid) = rec.lifecycle.gmail_draft_id {
        state.emit(Effect::ReloadDraftFromGmail {
            account: rec.account,
            draft: rec.id,
            gmail_draft_id: gid,
        });
    }
    Ok(())
}

pub(crate) fn apply_send_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<UndoEntryId, CoreError> {
    let Some(mut rec) = tx.read().draft(&draft)? else {
        return Err(CoreError::other("That draft is gone"));
    };
    if rec.in_outbox {
        return Err(CoreError::other("That draft is already sending"));
    }
    if let Err(msg) = validate_sendable(&rec) {
        return Err(CoreError::other(msg));
    }
    state.drop_open_draft(draft);
    rec.lifecycle.keep();
    rec.lifecycle.gmail_change_skipped = false;
    tx.put_draft(&rec)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    let undo_id = enqueue_outbox_send(tx, state, rec.account, rec.id, rec.thread)?;
    Ok(undo_id)
}

pub(crate) fn apply_discard_draft(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    draft: DraftId,
) -> Result<(), CoreError> {
    let rec = tx.read().draft(&draft)?;
    state.drop_open_draft(draft);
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
    rec: DraftRecord,
) -> Result<(), StoreError> {
    tx.delete_draft(&rec.id)?;
    tx.delete_draft_upserts(rec.account, &rec.id)?;
    if rec.lifecycle.gmail_draft_id.is_some() || rec.lifecycle.gmail_create_sent {
        tx.queue_op(&NewOp {
            account: rec.account,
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

pub(crate) fn apply_close_toast(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    outbox: OutboxId,
) -> Result<(), CoreError> {
    apply_outbox_event_tx(tx, state, outbox, OutboxEvent::ToastClosed)?;
    Ok(())
}
