pub mod accounts;
pub mod compose;
pub mod lifecycle;
pub mod notify;
pub mod outbox;
pub mod snooze;
pub mod splits;
pub mod triage;
pub mod unwanted;
pub mod workspace;

#[cfg(test)]
pub(crate) mod fake;

use crate::app::contract::Action;
use crate::app::effects::{AppError, Effect, Effects, MailView};
use crate::app::model::{AccountId, ActionNo, Millis, UndoAction, UndoEntryId};

pub(crate) fn require_account<M: MailView>(
    mail: &M,
    account: AccountId,
) -> Result<(), AppError<M::Error>> {
    if mail.account_exists(account)? {
        Ok(())
    } else {
        Err(AppError::refuse("That account is no longer in Supermonkey"))
    }
}

pub fn handle_action<M: MailView>(
    mail: &M,
    n: ActionNo,
    action: Action,
    now: Millis,
) -> Result<Effects, AppError<M::Error>> {
    Ok(match action {
        Action::Reset => compose::reset(mail)?,
        Action::Subscribe { sub, key } => workspace::subscribe(mail, sub, key)?,
        Action::Unsubscribe { sub } => workspace::unsubscribe(sub),
        Action::Modify(m) => triage::modify(mail, n, m)?,
        Action::Undo { account, entry } => undo(mail, account, entry)?,
        Action::CreateLabel {
            account,
            id,
            name,
            apply,
        } => triage::create_label(mail, n, account, id, &name, apply)?,
        Action::SaveDraft { draft, save } => compose::save_draft(mail, draft, save, now)?,
        Action::CloseComposer { draft } => compose::close_composer(mail, draft)?,
        Action::SendDraft { draft } => compose::send_draft(mail, n, draft, now)?,
        Action::DiscardDraft { draft } => compose::discard_draft(mail, draft)?,
        Action::CloseToast { outbox } => compose::close_toast(mail, outbox)?,
        Action::AckNotice { notice } => workspace::ack_notice(notice),
        Action::SetSetting(setting) => accounts::set_setting(mail, setting)?,
        Action::Pin {
            account,
            kind,
            value,
            split,
        } => splits::pin(mail, n, account, kind, &value, split)?,
        Action::SaveSplits {
            account,
            splits,
            deleted,
        } => splits::save_splits(mail, account, splits, deleted)?,
        Action::RemoveAccount { account } => accounts::remove_account(mail, account)?,
        Action::MoreResults { sub } => workspace::more_results(sub),
    })
}

pub fn undo<M: MailView>(
    mail: &M,
    account: AccountId,
    entry: UndoEntryId,
) -> Result<Effects, AppError<M::Error>> {
    require_account(mail, account)?;
    let Some(action) = mail.undo_entry(account, entry)? else {
        return Err(AppError::refuse("That change can no longer be undone"));
    };
    let mut effects = Effects::from(vec![Effect::DeleteUndo { account, entry }]);
    effects.append(match action {
        UndoAction::Mail { threads } => triage::undo_modify(mail, account, threads)?,
        UndoAction::Pin {
            pin_kind,
            value,
            previous,
        } => splits::undo_pin(mail, account, pin_kind, value, previous)?,
        UndoAction::Send { outbox } => compose::undo_send(mail, account, outbox)?,
    });
    Ok(effects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{PinKind, SplitId};
    use fake::{ANA, FakeMail};

    #[test]
    fn undo_consumes_its_entry_before_reverting_and_refuses_what_it_cannot_find() {
        let mut mail = FakeMail::with_accounts();
        mail.undo.insert(
            (ANA, UndoEntryId(4)),
            UndoAction::Pin {
                pin_kind: PinKind::Sender,
                value: "kim@kite.test".to_owned(),
                previous: None,
            },
        );
        assert_eq!(
            undo(&mail, ANA, UndoEntryId(4)).unwrap().as_slice(),
            [
                Effect::DeleteUndo {
                    account: ANA,
                    entry: UndoEntryId(4),
                },
                Effect::RemovePin {
                    account: ANA,
                    kind: PinKind::Sender,
                    value: "kim@kite.test".to_owned(),
                },
            ],
            "the entry is deleted first, then the pin it recorded is reverted"
        );
        for (account, entry, message) in [
            (ANA, 5, "That change can no longer be undone"),
            (AccountId(9), 4, "That account is no longer in Supermonkey"),
        ] {
            let refused = undo(&mail, account, UndoEntryId(entry));
            let Err(AppError::Refusal(refusal)) = refused else {
                panic!("expected a refusal, got {refused:?}");
            };
            assert_eq!(refusal.message, message, "undo is refused in these words");
        }
    }

    #[test]
    fn every_action_is_answered_by_its_rule() {
        let mail = FakeMail::with_accounts();
        let effects = handle_action(
            &mail,
            ActionNo(3),
            Action::Pin {
                account: ANA,
                kind: PinKind::Domain,
                value: "Kite.Test".to_owned(),
                split: SplitId(2),
            },
            Millis(0),
        )
        .unwrap();
        assert_eq!(
            effects.as_slice(),
            [Effect::SetPin {
                account: ANA,
                kind: PinKind::Domain,
                value: "kite.test".to_owned(),
                split: SplitId(2),
                undo: Some(UndoEntryId(3)),
            }],
            "a pin action reaches the pin rule with its action number"
        );
    }
}
