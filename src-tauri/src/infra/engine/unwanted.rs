use crate::app::contract::{BlockResult, BlockedSender, BlockedSenders, Unsubscribed};
use crate::app::effects::AppError;
use crate::app::model::{AccountId, Addr, Identity, ThreadId};
use crate::app::usecases::unwanted::{
    BlockOutcome, UnsubscribePlan, UnsubscribeTarget, decide_unsubscribe, map_block_outcome,
    select_block_pattern, select_sender_email, select_unsubscribe_target,
};
use crate::infra::gmail::{HttpClient, Priority as GmailPriority, one_click_unsubscribe};
use crate::infra::mime::{PlainMessage, build_plain, list_unsubscribe};
use crate::infra::store::{ReadPool, StoreError};

use super::interpreter::EngineView;
use super::runtime::Clock;
use super::sync::{AccountGmail, AccountManager};
use super::{CoreError, Platform};

fn refused(err: AppError<StoreError>) -> CoreError {
    match err {
        AppError::Refusal(refusal) => CoreError::other(refusal.message),
        AppError::Store(err) => CoreError::other(err.to_string()),
    }
}

async fn send_unsubscribe_mail(
    client: &AccountGmail,
    identity: &Identity,
    mail: PlainMail<'_>,
    clock: &Clock,
) -> Result<(), CoreError> {
    let from = identity.default_from();
    let to = Addr::new(mail.to);
    let raw = build_plain(&PlainMessage {
        from: &from,
        to: &to,
        subject: mail.subject,
        body: mail.body,
        date: clock.now(),
    })
    .map_err(|e| CoreError::internal(e.to_string()))?;
    client
        .check(
            client
                .gmail()
                .send_message(&raw, None, GmailPriority::P1)
                .await,
        )
        .await
        .map_err(|e| CoreError::other(format!("Couldn't unsubscribe: {e}")))?;
    Ok(())
}

#[derive(Clone, Copy)]
struct PlainMail<'a> {
    to: &'a str,
    subject: &'a str,
    body: &'a str,
}

#[expect(
    clippy::too_many_arguments,
    reason = "unsubscribe resolves thread message headers, dispatches HTTP/mailto/browser action, and reports result"
)]
pub(crate) async fn unsubscribe_thread(
    account: AccountId,
    thread: ThreadId,
    accounts: &AccountManager,
    pool: &ReadPool,
    http: &HttpClient,
    clock: &Clock,
    platform: &dyn Platform,
) -> Result<Unsubscribed, CoreError> {
    let UnsubscribeTarget {
        identity,
        sender,
        gmail_id,
    } = pool
        .with(|db| select_unsubscribe_target(&EngineView(db), account, thread))
        .map_err(refused)?;
    let client = accounts.gmail_session(account, "Sign in again to unsubscribe")?;
    client.ensure_online("Couldn't unsubscribe while offline")?;

    let meta = client
        .check(
            client
                .gmail()
                .get_message_headers(
                    &gmail_id,
                    &["List-Unsubscribe", "List-Unsubscribe-Post"],
                    GmailPriority::P1,
                )
                .await,
        )
        .await
        .map_err(|err| CoreError::other(format!("Couldn't unsubscribe: {err}")))?;

    let plan = decide_unsubscribe(list_unsubscribe(
        meta.header("List-Unsubscribe"),
        meta.header("List-Unsubscribe-Post"),
    ));
    match plan {
        UnsubscribePlan::OneClick { url } => {
            one_click_unsubscribe(http, &url)
                .await
                .map_err(|e| CoreError::other(format!("Couldn't unsubscribe: {e}")))?;
            Ok(Unsubscribed::OneClick { sender })
        }
        UnsubscribePlan::SendMail { to, subject, body } => {
            let mail = PlainMail {
                to: &to,
                subject: &subject,
                body: &body,
            };
            send_unsubscribe_mail(&client, &identity, mail, clock).await?;
            Ok(Unsubscribed::Emailed { sender })
        }
        UnsubscribePlan::OpenPage { url } => {
            platform.open_url(&url)?;
            Ok(Unsubscribed::OpenedPage { sender })
        }
        UnsubscribePlan::NoLink => Ok(Unsubscribed::NoLink { sender }),
    }
}

pub(crate) fn sender_threads(
    account: AccountId,
    thread: ThreadId,
    pool: &ReadPool,
) -> Result<Vec<ThreadId>, CoreError> {
    pool.with(
        |db| match select_sender_email(&EngineView(db), account, thread)? {
            Some(email) => db.sender_inbox_threads(account, &email),
            None => Ok(Vec::new()),
        },
    )
    .map_err(|e| CoreError::internal(e.to_string()))
}

pub(crate) async fn block_sender(
    account: AccountId,
    thread: ThreadId,
    domain_wide: bool,
    accounts: &AccountManager,
    pool: &ReadPool,
) -> Result<BlockResult, CoreError> {
    let pattern = pool
        .with(|db| select_block_pattern(&EngineView(db), account, thread, domain_wide))
        .map_err(refused)?;

    let client = accounts.gmail_session(account, "Sign in again to block senders")?;
    client.ensure_online("Couldn't block sender while offline")?;

    let outcome = match client
        .check(
            client
                .gmail()
                .create_trash_filter(&pattern, GmailPriority::P1)
                .await,
        )
        .await
    {
        Ok(_) => BlockOutcome::Created,
        Err(err) if err.is_duplicate_filter() => BlockOutcome::Duplicate,
        Err(err) if err.is_missing_scope() => BlockOutcome::MissingScope,
        Err(err) => BlockOutcome::Failed(err.to_string()),
    };
    map_block_outcome(pattern, outcome).map_err(|refusal| CoreError::other(refusal.message))
}

pub(crate) async fn list_blocked_senders(
    account: AccountId,
    accounts: &AccountManager,
) -> Result<BlockedSenders, CoreError> {
    let client = accounts.gmail_session(account, "Sign in again to view blocked senders")?;
    match client
        .check(client.gmail().list_filters(GmailPriority::P1).await)
        .await
    {
        Ok(filters) => {
            let senders = filters
                .into_iter()
                .filter_map(|f| {
                    f.blocked_sender()?;
                    Some(BlockedSender {
                        id: f.id.0,
                        from: f.criteria.from?,
                    })
                })
                .collect();
            Ok(BlockedSenders::List { senders })
        }
        Err(err) if err.is_missing_scope() => Ok(BlockedSenders::NeedsPermission),
        Err(err) => Err(CoreError::other(err.to_string())),
    }
}

pub(crate) async fn unblock_sender(
    account: AccountId,
    filter_id: &str,
    accounts: &AccountManager,
) -> Result<(), CoreError> {
    let client = accounts.gmail_session(account, "Sign in again to unblock senders")?;
    let filters = client
        .check(client.gmail().list_filters(GmailPriority::P1).await)
        .await
        .map_err(|err| CoreError::other(err.to_string()))?;
    let Some(matched) = filters
        .into_iter()
        .find(|f| f.id.0 == filter_id && f.blocked_sender().is_some())
    else {
        return Err(CoreError::other("Blocked sender not found"));
    };
    client
        .check(
            client
                .gmail()
                .delete_filter(&matched.id, GmailPriority::P1)
                .await,
        )
        .await
        .map_err(|err| CoreError::other(err.to_string()))
}
