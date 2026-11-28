use crate::app::contract::Setting;
use crate::app::effects::{AppError, Effect, Effects, MailView};
use crate::app::model::{AccountId, SettingKey};

use super::require_account;

pub fn set_setting<M: MailView>(mail: &M, setting: Setting) -> Result<Effects, AppError<M::Error>> {
    let mut effects = Effects::new();
    match setting {
        Setting::RemoteImages { on } => effects.push(Effect::SetSetting {
            account: None,
            key: SettingKey::RemoteImages,
            on,
        }),
        Setting::Muted { account, on } => {
            require_account(mail, account)?;
            effects.push(Effect::SetSetting {
                account: Some(account),
                key: SettingKey::Muted,
                on,
            });
            effects.push(Effect::RefreshBadge);
        }
    }
    Ok(effects)
}

pub fn remove_account<M: MailView>(mail: &M, account: AccountId) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    let Some(email) = mail.account_email(account)? else {
        return Ok(effects);
    };
    let drafts = mail.drafts_for_account(account)?;
    let outbox_drafts = mail.outbox_draft_ids(account)?;
    for draft in drafts {
        effects.push(Effect::DropComposer(draft.id.clone()));
        effects.push(Effect::RemoveDraftFiles(draft.id));
    }
    for draft in outbox_drafts {
        effects.push(Effect::RemoveDraftFiles(draft));
    }
    let files = mail.attachment_files(account)?;
    if !files.is_empty() {
        effects.push(Effect::RemoveAttachmentFiles(files));
    }
    effects.push(Effect::StopSearching(account));
    effects.push(Effect::RemoveAccountData(account));
    effects.push(Effect::RemoveAccount { account, email });
    effects.push(Effect::RefreshBadge);
    effects.push(Effect::KickSnooze);
    Ok(effects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{DraftId, Millis, OutboxId, OutboxItem, OutboxState, Rev};
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, draft};

    #[test]
    fn remote_images_apply_to_the_app_and_mute_to_one_known_account() {
        let mail = FakeMail::with_accounts();
        assert_eq!(
            set_setting(&mail, Setting::RemoteImages { on: false })
                .unwrap()
                .as_slice(),
            [Effect::SetSetting {
                account: None,
                key: SettingKey::RemoteImages,
                on: false,
            }],
            "remote images are an app setting"
        );
        assert_eq!(
            set_setting(
                &mail,
                Setting::Muted {
                    account: BEN,
                    on: true
                }
            )
            .unwrap()
            .as_slice(),
            [
                Effect::SetSetting {
                    account: Some(BEN),
                    key: SettingKey::Muted,
                    on: true,
                },
                Effect::RefreshBadge,
            ],
            "muting an account also refreshes the badge"
        );
        assert!(
            matches!(
                set_setting(
                    &mail,
                    Setting::Muted {
                        account: AccountId(9),
                        on: true
                    }
                ),
                Err(AppError::Refusal(_))
            ),
            "muting an unknown account is refused"
        );
    }

    #[test]
    fn removing_an_account_closes_its_composers_removes_its_files_then_its_data() {
        let mut mail = FakeMail::with_accounts();
        mail.drafts = vec![draft("d1", ANA), draft("d2", BEN), draft("d3", ANA)];
        mail.outbox = vec![OutboxItem {
            id: OutboxId(1),
            account: ANA,
            draft: DraftId("d3".to_owned()),
            thread: None,
            send_after: Millis(0),
            state: OutboxState::Waiting,
            gmail_draft_id: None,
            sent_message_id: None,
            undo_requested: false,
            toast_closed: false,
            delayed: false,
            rev: Rev(1),
        }];
        mail.files
            .insert(ANA, vec!["/attachments/a.pdf".to_owned()]);
        let d = |id: &str| DraftId(id.to_owned());

        assert_eq!(
            remove_account(&mail, ANA).unwrap().as_slice(),
            [
                Effect::DropComposer(d("d1")),
                Effect::RemoveDraftFiles(d("d1")),
                Effect::DropComposer(d("d3")),
                Effect::RemoveDraftFiles(d("d3")),
                Effect::RemoveDraftFiles(d("d3")),
                Effect::RemoveAttachmentFiles(vec!["/attachments/a.pdf".to_owned()]),
                Effect::StopSearching(ANA),
                Effect::RemoveAccountData(ANA),
                Effect::RemoveAccount {
                    account: ANA,
                    email: "ana@acme.test".to_owned(),
                },
                Effect::RefreshBadge,
                Effect::KickSnooze,
            ],
            "only this account's drafts, outbox and files go, before its data"
        );
        assert!(
            remove_account(&mail, AccountId(9))
                .unwrap()
                .as_slice()
                .is_empty(),
            "removing an unknown account does nothing"
        );
    }
}
