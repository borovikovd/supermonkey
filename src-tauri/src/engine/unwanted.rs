use std::sync::Arc;

use crate::db::{Db, MessageRecord, ReadPool, StoreError, ThreadRow};
use crate::gmail::{HttpClient, Priority as GmailPriority, one_click_unsubscribe};
use crate::mime::{Mailto, PlainMessage, build_plain, list_unsubscribe};
use crate::model::ipc::{BlockResult, BlockedSender, BlockedSenders, Unsubscribed};
use crate::model::{AccountId, Addr, Identity, ThreadId, email_domain};

use super::runtime::Clock;
use super::sync::{AccountGmail, AccountManager};
use super::{CoreError, Platform};

struct ThreadTarget {
    identity: Identity,
    row: ThreadRow,
    other_msg: Option<MessageRecord>,
    fallback_msg: Option<MessageRecord>,
}

fn load_thread_target_db(
    db: Db<'_>,
    account: AccountId,
    thread: ThreadId,
) -> Result<ThreadTarget, StoreError> {
    let acct = db
        .account(account)?
        .ok_or(StoreError::NotFound("account"))?;
    let row = db
        .thread_row(thread)?
        .ok_or(StoreError::NotFound("thread"))?;
    if row.account != account {
        return Err(StoreError::Invalid("thread belongs to another account"));
    }
    let identity = acct.into_identity();
    let mut msgs = db.thread_messages(thread)?;
    // Prefer the latest live message from someone else, then any non-draft
    // message from someone else so concurrent trash/spam (or acting from Trash/Spam)
    // still targets the external sender instead of our own reply.
    let other_pos = msgs
        .iter()
        .rposition(|m| m.is_live && !identity.is_mine(&m.from.email))
        .or_else(|| {
            msgs.iter()
                .rposition(|m| !m.is_draft && !identity.is_mine(&m.from.email))
        });
    let other_msg = other_pos.map(|i| msgs.swap_remove(i));
    let fallback_msg = if other_msg.is_none() {
        msgs.iter()
            .rposition(|m| !m.is_draft)
            .map(|i| msgs.swap_remove(i))
    } else {
        None
    };
    Ok(ThreadTarget {
        identity,
        row,
        other_msg,
        fallback_msg,
    })
}

async fn load_thread_target(
    pool: &Arc<ReadPool>,
    account: AccountId,
    thread: ThreadId,
) -> Result<ThreadTarget, CoreError> {
    pool.read(move |db| load_thread_target_db(db, account, thread))
        .await
        .map_err(|e| CoreError::other(e.to_string()))
}

async fn send_unsubscribe_mailto(
    client: &AccountGmail,
    identity: &Identity,
    mailto: Mailto,
    clock: &Clock,
) -> Result<(), CoreError> {
    let from = identity.default_from();
    let to = Addr::new(mailto.to);
    let subject = if mailto.subject.is_empty() {
        "Unsubscribe"
    } else {
        &mailto.subject
    };
    let raw = build_plain(&PlainMessage {
        from: &from,
        to: &to,
        subject,
        body: &mailto.body,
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

#[expect(
    clippy::too_many_arguments,
    reason = "unsubscribe resolves thread message headers, dispatches HTTP/mailto/browser action, and reports result"
)]
pub(crate) async fn unsubscribe_thread(
    account: AccountId,
    thread: ThreadId,
    accounts: &AccountManager,
    pool: &Arc<ReadPool>,
    http: &HttpClient,
    clock: &Clock,
    platform: &dyn Platform,
) -> Result<Unsubscribed, CoreError> {
    let target = load_thread_target(pool, account, thread).await?;
    let target_msg = target
        .other_msg
        .or(target.fallback_msg)
        .ok_or_else(|| CoreError::other(StoreError::NotFound("message").to_string()))?;

    let sender = target_msg
        .from
        .name
        .filter(|n| !n.is_empty())
        .unwrap_or(target_msg.from.email);
    let client = accounts.gmail_session(account, "Sign in again to unsubscribe")?;
    client.ensure_online("Couldn't unsubscribe while offline")?;

    let meta = client
        .check(
            client
                .gmail()
                .get_message_headers(
                    &target_msg.gmail_id,
                    &["List-Unsubscribe", "List-Unsubscribe-Post"],
                    GmailPriority::P1,
                )
                .await,
        )
        .await
        .map_err(|err| CoreError::other(format!("Couldn't unsubscribe: {err}")))?;

    let parsed = list_unsubscribe(
        meta.header("List-Unsubscribe"),
        meta.header("List-Unsubscribe-Post"),
    );

    if let Some(url) = parsed.one_click {
        one_click_unsubscribe(http, &url)
            .await
            .map_err(|e| CoreError::other(format!("Couldn't unsubscribe: {e}")))?;
        return Ok(Unsubscribed::OneClick { sender });
    }
    if let Some(mailto) = parsed.mailto {
        send_unsubscribe_mailto(&client, &target.identity, mailto, clock).await?;
        return Ok(Unsubscribed::Emailed { sender });
    }
    if let Some(url) = parsed.url {
        platform.open_url(&url)?;
        return Ok(Unsubscribed::OpenedPage { sender });
    }
    Ok(Unsubscribed::NoLink { sender })
}

pub(crate) fn sender_threads(
    db: Db<'_>,
    account: AccountId,
    thread: ThreadId,
) -> Result<Vec<ThreadId>, CoreError> {
    let Ok(target) = load_thread_target_db(db, account, thread) else {
        return Ok(Vec::new());
    };
    let Some(sender) = target.other_msg else {
        return Ok(Vec::new());
    };
    db.sender_inbox_threads(account, &sender.from.email)
        .map_err(|e| CoreError::internal(e.to_string()))
}

pub(crate) async fn block_sender(
    account: AccountId,
    thread: ThreadId,
    domain_wide: bool,
    accounts: &AccountManager,
    pool: &Arc<ReadPool>,
) -> Result<BlockResult, CoreError> {
    let target = load_thread_target(pool, account, thread).await?;
    let from_email = target
        .other_msg
        .map_or(target.row.sender_email, |m| m.from.email);

    let pattern = if domain_wide {
        let dom = email_domain(&from_email)
            .ok_or_else(|| CoreError::other("Sender has no domain to block"))?;
        format!("@{dom}")
    } else {
        from_email.trim().to_ascii_lowercase()
    };

    let client = accounts.gmail_session(account, "Sign in again to block senders")?;
    client.ensure_online("Couldn't block sender while offline")?;

    match client
        .check(
            client
                .gmail()
                .create_trash_filter(&pattern, GmailPriority::P1)
                .await,
        )
        .await
    {
        Ok(_) => Ok(BlockResult::Blocked { from: pattern }),
        Err(err) if err.is_duplicate_filter() => Ok(BlockResult::Blocked { from: pattern }),
        Err(err) if err.is_missing_scope() => Ok(BlockResult::NeedsPermission),
        Err(err) => Err(CoreError::other(err.to_string())),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewMessage, with_write_tx};
    use crate::model::{GmailMessageId, GmailThreadId, LabelSet, Millis, SystemLabel};

    fn trashed_msg(gmail_id: &str, date: i64, from: Addr, to: &str) -> NewMessage {
        let mut labels = LabelSet::new();
        labels.insert(SystemLabel::Trash.label_id());
        NewMessage {
            gmail_id: GmailMessageId(gmail_id.to_owned()),
            date: Millis(date),
            from,
            to: vec![Addr::new(to)],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            subject: "Weekly news".to_owned(),
            snippet: "hi".to_owned(),
            message_id_hdr: None,
            in_reply_to: None,
            references: Vec::new(),
            is_list: true,
            is_draft: false,
            sm_draft_id: None,
            labels,
            has_attachments: Some(false),
        }
    }

    #[test]
    fn thread_target_prefers_external_sender_even_after_thread_is_trashed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unwanted.db");
        let target = with_write_tx(&path, |tx| {
            let acct = tx.create_account("me@acme.test", "Me")?;
            let tid = tx.place_thread(acct.id, &GmailThreadId("gt-1".to_owned()), None)?;
            tx.upsert_message(
                acct.id,
                tid,
                &trashed_msg(
                    "gm-1",
                    1_000,
                    Addr::named("News Co", "news@news.test"),
                    "me@acme.test",
                ),
            )?;
            tx.upsert_message(
                acct.id,
                tid,
                &trashed_msg(
                    "gm-2",
                    2_000,
                    Addr::named("Me", "me@acme.test"),
                    "news@news.test",
                ),
            )?;
            tx.derive_thread(tid)?;
            load_thread_target_db(tx.read(), acct.id, tid)
        })
        .unwrap();

        let other = target
            .other_msg
            .expect("external sender must still be selected when thread is trashed");
        assert_eq!(other.from.email, "news@news.test");
    }
}
