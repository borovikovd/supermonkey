pub mod accounts;
pub mod lifecycle;
pub mod notify;
pub mod outbox;
pub mod snooze;
pub mod splits;
pub mod triage;
pub mod workspace;

#[cfg(test)]
pub(crate) mod fake;

use crate::app::effects::{AppError, MailView};
use crate::app::model::AccountId;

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
