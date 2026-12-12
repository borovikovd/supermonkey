use crate::db::{UndoAction, WriteTx};
use crate::model::ipc::{Setting, SplitInfo};
use crate::model::query::Query;
use crate::model::{AccountId, PinKind, SettingKey, Split, SplitId, SplitKind, UndoEntryId};

use super::CoreError;
use super::core::require_account;
use super::events::Effect;
use super::writer_state::WriterState;

pub(crate) fn apply_setting(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    setting: Setting,
) -> Result<(), CoreError> {
    match setting {
        Setting::RemoteImages { on } => {
            tx.set_setting(None, SettingKey::RemoteImages, on)?;
        }
        Setting::Muted { account, on } => {
            let _acct = require_account(tx.read(), account)?;
            tx.set_setting(Some(account), SettingKey::Muted, on)?;
            state.emit(Effect::RefreshBadge);
        }
    }
    Ok(())
}

pub(crate) fn apply_pin(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    kind: PinKind,
    value: &str,
    split: SplitId,
) -> Result<UndoEntryId, CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let trimmed = value.trim();
    let normalized = match kind {
        PinKind::Sender | PinKind::Domain => trimmed.to_ascii_lowercase(),
        PinKind::Label => trimmed.to_owned(),
    };
    let prev = tx.set_pin(account, kind, &normalized, split)?;
    let undo_id = tx.record_undo(
        account,
        None,
        &UndoAction::Pin {
            pin_kind: kind,
            value: normalized,
            previous: prev,
        },
    )?;
    Ok(undo_id)
}

pub(crate) fn apply_save_splits(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    splits: Vec<SplitInfo>,
    deleted: &[SplitId],
) -> Result<(), CoreError> {
    let _acct = require_account(tx.read(), account)?;
    let mut converted = Vec::with_capacity(splits.len());
    for (idx, s) in splits.into_iter().enumerate() {
        if s.kind == SplitKind::Custom
            && !s.query.trim().is_empty()
            && let Err(err) = Query::parse_rule(&s.query)
        {
            return Err(CoreError::split_rule(s.id, err.to_string()));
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

pub(crate) fn apply_remove_account(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    account: AccountId,
) -> Result<(), CoreError> {
    let Some(acct) = tx.read().account(account)? else {
        return Ok(());
    };
    let drafts = tx.read().drafts_for_account(account)?;
    let outbox_rows = tx.read().outbox_for_account(account)?;
    for d in drafts {
        state.drop_open_draft(d.id.clone());
        state.emit(Effect::RemoveDraftFiles(d.id));
    }
    for o in outbox_rows {
        state.emit(Effect::RemoveDraftFiles(o.item.draft));
    }
    let files = tx.read().attachment_files(account)?;
    if !files.is_empty() {
        state.emit(Effect::RemoveAttachmentFiles(files));
    }
    state.emit(Effect::CancelAccountListings(account));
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
