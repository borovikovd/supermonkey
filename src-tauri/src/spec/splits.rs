use super::mailbox::{Mailbox, Verdict};
use super::vocabulary::{AccountId, PinKind, SplitId};

pub fn undo_pin(
    mail: &mut dyn Mailbox,
    account: AccountId,
    kind: PinKind,
    value: &str,
    previous: Option<SplitId>,
) -> Verdict {
    if let Some(split) = previous
        && mail.split_exists(account, split)?
    {
        return mail.pin(account, kind, value, split);
    }
    mail.unpin(account, kind, value)
}
