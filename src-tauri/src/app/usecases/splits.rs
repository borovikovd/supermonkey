use crate::app::contract::SplitInfo;
use crate::app::effects::{AppError, Effect, Effects, MailView, Refusal};
use crate::app::model::query::Query;
use crate::app::model::{AccountId, ActionNo, PinKind, Split, SplitId, SplitKind, UndoEntryId};

use super::require_account;

#[expect(
    clippy::too_many_arguments,
    reason = "pin unpacks the action's fields next to the view and the action number"
)]
pub fn pin<M: MailView>(
    mail: &M,
    n: ActionNo,
    account: AccountId,
    kind: PinKind,
    value: &str,
    split: SplitId,
) -> Result<Effects, AppError<M::Error>> {
    require_account(mail, account)?;
    let trimmed = value.trim();
    let normalized = match kind {
        PinKind::Sender | PinKind::Domain => trimmed.to_ascii_lowercase(),
        PinKind::Label => trimmed.to_owned(),
    };
    Ok(vec![Effect::SetPin {
        account,
        kind,
        value: normalized,
        split,
        undo: Some(UndoEntryId(n.0)),
    }]
    .into())
}

pub fn undo_pin<M: MailView>(
    mail: &M,
    account: AccountId,
    kind: PinKind,
    value: String,
    previous: Option<SplitId>,
) -> Result<Effects, M::Error> {
    let still_there = match previous {
        Some(split) => mail.split_ids(account)?.contains(&split).then_some(split),
        None => None,
    };
    let effect = match still_there {
        Some(split) => Effect::SetPin {
            account,
            kind,
            value,
            split,
            undo: None,
        },
        None => Effect::RemovePin {
            account,
            kind,
            value,
        },
    };
    Ok(vec![effect].into())
}

pub fn save_splits<M: MailView>(
    mail: &M,
    account: AccountId,
    splits: Vec<SplitInfo>,
    deleted: Vec<SplitId>,
) -> Result<Effects, AppError<M::Error>> {
    require_account(mail, account)?;
    let mut converted = Vec::with_capacity(splits.len());
    for (idx, s) in splits.into_iter().enumerate() {
        if s.kind == SplitKind::Custom
            && !s.query.trim().is_empty()
            && let Err(err) = Query::parse_rule(&s.query)
        {
            return Err(AppError::Refusal(Refusal::split_rule(
                s.id,
                err.to_string(),
            )));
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
    Ok(vec![Effect::SaveSplits {
        account,
        splits: converted,
        deleted,
    }]
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::contract::RejectReason;
    use crate::app::usecases::fake::{ANA, FakeMail};

    fn info(id: i64, kind: SplitKind, query: &str) -> SplitInfo {
        SplitInfo {
            id: SplitId(id),
            name: format!("Split {id}"),
            kind,
            query: query.to_owned(),
            enabled: true,
            hide_when_empty: false,
        }
    }

    #[test]
    fn pin_trims_lowercases_senders_and_domains_keeps_label_case_and_can_be_undone() {
        let mail = FakeMail::with_accounts();
        let pinned = |kind, value| {
            pin(&mail, ActionNo(9), ANA, kind, value, SplitId(3))
                .unwrap()
                .as_slice()
                .to_vec()
        };
        let expected = |kind, value: &str| {
            vec![Effect::SetPin {
                account: ANA,
                kind,
                value: value.to_owned(),
                split: SplitId(3),
                undo: Some(UndoEntryId(9)),
            }]
        };
        assert_eq!(
            pinned(PinKind::Sender, "  Kim@Kite.Test "),
            expected(PinKind::Sender, "kim@kite.test"),
            "a sender is trimmed and lowercased"
        );
        assert_eq!(
            pinned(PinKind::Domain, "KITE.test"),
            expected(PinKind::Domain, "kite.test"),
            "a domain is lowercased"
        );
        assert_eq!(
            pinned(PinKind::Label, " L_Work "),
            expected(PinKind::Label, "L_Work"),
            "a label keeps its case"
        );
        assert!(
            matches!(
                pin(
                    &mail,
                    ActionNo(9),
                    AccountId(9),
                    PinKind::Sender,
                    "a@b.test",
                    SplitId(3)
                ),
                Err(AppError::Refusal(_))
            ),
            "an unknown account is refused"
        );
    }

    #[test]
    fn undoing_a_pin_restores_the_earlier_split_only_while_it_still_exists() {
        let mut mail = FakeMail::with_accounts();
        mail.splits.insert(ANA, vec![SplitId(1), SplitId(2)]);
        let undone = |previous| {
            undo_pin(
                &mail,
                ANA,
                PinKind::Sender,
                "kim@kite.test".to_owned(),
                previous,
            )
            .unwrap()
            .as_slice()
            .to_vec()
        };
        let removed = vec![Effect::RemovePin {
            account: ANA,
            kind: PinKind::Sender,
            value: "kim@kite.test".to_owned(),
        }];
        assert_eq!(
            undone(Some(SplitId(2))),
            [Effect::SetPin {
                account: ANA,
                kind: PinKind::Sender,
                value: "kim@kite.test".to_owned(),
                split: SplitId(2),
                undo: None,
            }],
            "the pin goes back to the split it had before"
        );
        assert_eq!(
            undone(Some(SplitId(7))),
            removed,
            "a split deleted since is not restored; the pin is removed"
        );
        assert_eq!(undone(None), removed, "a pin that was new is removed");
    }

    #[test]
    fn save_splits_numbers_them_in_order_and_refuses_a_custom_rule_that_does_not_parse() {
        let mail = FakeMail::with_accounts();
        let effects = save_splits(
            &mail,
            ANA,
            vec![
                info(0, SplitKind::Custom, "is:list"),
                info(4, SplitKind::Custom, "  "),
                info(1, SplitKind::Important, "("),
            ],
            vec![SplitId(6)],
        )
        .unwrap();
        let [
            Effect::SaveSplits {
                account,
                splits,
                deleted,
            },
        ] = effects.as_slice()
        else {
            panic!("expected one save, got {effects:?}");
        };
        assert_eq!(*account, ANA, "the save is for the asked account");
        assert_eq!(*deleted, [SplitId(6)], "deleted splits are passed on");
        assert_eq!(
            splits
                .iter()
                .map(|s| (s.id, s.position, s.query.as_str()))
                .collect::<Vec<_>>(),
            [
                (SplitId(0), 0, "is:list"),
                (SplitId(4), 1, "  "),
                (SplitId(1), 2, "("),
            ],
            "positions follow the given order; a blank rule and a non-custom split are not parsed"
        );

        let refused = save_splits(
            &mail,
            ANA,
            vec![info(4, SplitKind::Custom, "(")],
            Vec::new(),
        );
        let Err(AppError::Refusal(refusal)) = refused else {
            panic!("expected a refusal, got {refused:?}");
        };
        assert_eq!(
            refusal.reason,
            RejectReason::SplitRule { split: SplitId(4) },
            "the refusal names the split whose rule is wrong"
        );
        assert_eq!(
            refusal.message,
            Query::parse_rule("(").unwrap_err().to_string(),
            "and carries the parser's own message"
        );
    }
}
