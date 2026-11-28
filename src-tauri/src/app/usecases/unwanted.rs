use crate::app::contract::BlockResult;
use crate::app::effects::{AppError, MailView, Refusal};
use crate::app::model::{
    AccountId, GmailMessageId, Identity, ListUnsubscribe, Thread, ThreadId, email_domain,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsubscribeTarget {
    pub identity: Identity,
    pub sender: String,
    pub gmail_id: GmailMessageId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsubscribePlan {
    OneClick {
        url: String,
    },
    SendMail {
        to: String,
        subject: String,
        body: String,
    },
    OpenPage {
        url: String,
    },
    NoLink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockOutcome {
    Created,
    Duplicate,
    MissingScope,
    Failed(String),
}

fn newest_from_someone_else(thread: &Thread, identity: &Identity) -> Option<usize> {
    thread
        .messages()
        .iter()
        .rposition(|msg| msg.is_live() && !identity.is_mine(&msg.from.email))
}

fn owned_thread<M: MailView>(
    mail: &M,
    account: AccountId,
    thread: ThreadId,
) -> Result<Identity, AppError<M::Error>> {
    let identity = mail
        .identity(account)?
        .ok_or_else(|| AppError::refuse("account not found"))?;
    let meta = mail
        .thread_meta(thread)?
        .ok_or_else(|| AppError::refuse("thread not found"))?;
    if meta.account != account {
        return Err(AppError::refuse("thread belongs to another account"));
    }
    Ok(identity)
}

pub fn select_unsubscribe_target<M: MailView>(
    mail: &M,
    account: AccountId,
    thread: ThreadId,
) -> Result<UnsubscribeTarget, AppError<M::Error>> {
    let identity = owned_thread(mail, account, thread)?;
    let messages = mail.thread(thread)?;
    let position = newest_from_someone_else(&messages, &identity)
        .or_else(|| messages.messages().iter().rposition(|msg| !msg.is_draft))
        .ok_or_else(|| AppError::refuse("message not found"))?;
    let target = messages.into_messages().swap_remove(position);
    Ok(UnsubscribeTarget {
        identity,
        sender: target
            .from
            .name
            .filter(|name| !name.is_empty())
            .unwrap_or(target.from.email),
        gmail_id: target.gmail_id,
    })
}

#[must_use]
pub fn decide_unsubscribe(options: ListUnsubscribe) -> UnsubscribePlan {
    if let Some(url) = options.one_click {
        return UnsubscribePlan::OneClick { url };
    }
    if let Some(mailto) = options.mailto {
        return UnsubscribePlan::SendMail {
            to: mailto.to,
            subject: if mailto.subject.is_empty() {
                "Unsubscribe".to_owned()
            } else {
                mailto.subject
            },
            body: mailto.body,
        };
    }
    match options.url {
        Some(url) => UnsubscribePlan::OpenPage { url },
        None => UnsubscribePlan::NoLink,
    }
}

pub fn select_block_pattern<M: MailView>(
    mail: &M,
    account: AccountId,
    thread: ThreadId,
    domain_wide: bool,
) -> Result<String, AppError<M::Error>> {
    let identity = owned_thread(mail, account, thread)?;
    let messages = mail.thread(thread)?;
    let from_email = match newest_from_someone_else(&messages, &identity) {
        Some(position) => messages.into_messages().swap_remove(position).from.email,
        None => mail.thread_sender_email(thread)?.unwrap_or_default(),
    };
    if domain_wide {
        let domain = email_domain(&from_email)
            .ok_or_else(|| AppError::refuse("Sender has no domain to block"))?;
        Ok(format!("@{domain}"))
    } else {
        Ok(from_email.trim().to_ascii_lowercase())
    }
}

pub fn select_sender_email<M: MailView>(
    mail: &M,
    account: AccountId,
    thread: ThreadId,
) -> Result<Option<String>, M::Error> {
    let Some(meta) = mail.thread_meta(thread)? else {
        return Ok(None);
    };
    if meta.account != account {
        return Ok(None);
    }
    let Some(identity) = mail.identity(account)? else {
        return Ok(None);
    };
    let messages = mail.thread(thread)?;
    Ok(newest_from_someone_else(&messages, &identity)
        .map(|position| messages.into_messages().swap_remove(position).from.email))
}

pub fn map_block_outcome(pattern: String, outcome: BlockOutcome) -> Result<BlockResult, Refusal> {
    match outcome {
        BlockOutcome::Created | BlockOutcome::Duplicate => {
            Ok(BlockResult::Blocked { from: pattern })
        }
        BlockOutcome::MissingScope => Ok(BlockResult::NeedsPermission),
        BlockOutcome::Failed(message) => Err(Refusal::other(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{Addr, Mailto, MessageFacts};
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, gmail, message};

    fn from(id: i64, sender: Addr, labels: &[&str]) -> MessageFacts {
        let mut msg = message(id, labels);
        msg.from = sender;
        msg
    }

    fn refusal<T: std::fmt::Debug>(
        result: Result<T, AppError<std::convert::Infallible>>,
    ) -> String {
        match result {
            Err(AppError::Refusal(refusal)) => refusal.message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn conversation() -> FakeMail {
        FakeMail::with_accounts()
            .thread(
                ANA,
                5,
                None,
                vec![
                    from(1, Addr::named("Kim Kite", " Kim@Kite.Test "), &["INBOX"]),
                    from(2, Addr::new("ana@acme.test"), &["SENT"]),
                    from(3, Addr::named("News", "news@list.test"), &["TRASH"]),
                    from(4, Addr::new("ana@acme.test"), &["DRAFT"]),
                ],
            )
            .thread(
                ANA,
                6,
                None,
                vec![from(7, Addr::new("ana@acme.test"), &["SENT"])],
            )
            .thread(
                ANA,
                7,
                None,
                vec![from(8, Addr::new("ana@acme.test"), &["DRAFT"])],
            )
            .thread(BEN, 8, None, vec![message(9, &["INBOX"])])
    }

    #[test]
    fn unsubscribe_targets_the_newest_live_message_from_someone_else_or_the_newest_sent() {
        let mail = conversation();
        let target = select_unsubscribe_target(&mail, ANA, ThreadId(5)).unwrap();
        assert_eq!(
            (target.sender.as_str(), &target.gmail_id),
            ("Kim Kite", &gmail(1)),
            "the trashed newsletter and my own reply are passed over; the sender is shown by name"
        );
        assert!(
            target.identity.is_mine("ana@acme.test"),
            "the account's own identity comes with the target"
        );

        let own = select_unsubscribe_target(&mail, ANA, ThreadId(6)).unwrap();
        assert_eq!(
            (own.sender.as_str(), &own.gmail_id),
            ("ana@acme.test", &gmail(7)),
            "with nobody else in the conversation the newest non-draft is used, shown by address"
        );
    }

    #[test]
    fn unsubscribe_and_block_refuse_in_the_words_they_always_used() {
        let mail = conversation();
        for (account, thread, message) in [
            (AccountId(9), 5, "account not found"),
            (ANA, 99, "thread not found"),
            (ANA, 8, "thread belongs to another account"),
        ] {
            assert_eq!(
                refusal(select_unsubscribe_target(&mail, account, ThreadId(thread))),
                message,
                "unsubscribe refuses in these words"
            );
            assert_eq!(
                refusal(select_block_pattern(
                    &mail,
                    account,
                    ThreadId(thread),
                    false
                )),
                message,
                "block refuses in the same words"
            );
        }
        assert_eq!(
            refusal(select_unsubscribe_target(&mail, ANA, ThreadId(7))),
            "message not found",
            "a conversation holding only a draft has nothing to unsubscribe from"
        );
    }

    #[test]
    fn an_unsubscribe_prefers_one_click_then_mail_then_the_page() {
        let mailto = |subject: &str| Mailto {
            to: "leave@list.test".to_owned(),
            subject: subject.to_owned(),
            body: "bye".to_owned(),
        };
        let options =
            |one_click: Option<&str>, mailto: Option<Mailto>, url: Option<&str>| ListUnsubscribe {
                one_click: one_click.map(str::to_owned),
                mailto,
                url: url.map(str::to_owned),
            };
        assert_eq!(
            decide_unsubscribe(options(
                Some("https://a.test/1"),
                Some(mailto("x")),
                Some("https://a.test/p")
            )),
            UnsubscribePlan::OneClick {
                url: "https://a.test/1".to_owned()
            },
            "one-click wins over everything"
        );
        assert_eq!(
            decide_unsubscribe(options(None, Some(mailto("")), Some("https://a.test/p"))),
            UnsubscribePlan::SendMail {
                to: "leave@list.test".to_owned(),
                subject: "Unsubscribe".to_owned(),
                body: "bye".to_owned(),
            },
            "a mail without a subject is sent as Unsubscribe"
        );
        assert_eq!(
            decide_unsubscribe(options(None, Some(mailto("Stop")), None)),
            UnsubscribePlan::SendMail {
                to: "leave@list.test".to_owned(),
                subject: "Stop".to_owned(),
                body: "bye".to_owned(),
            },
            "a given subject is kept"
        );
        assert_eq!(
            decide_unsubscribe(options(None, None, Some("https://a.test/p"))),
            UnsubscribePlan::OpenPage {
                url: "https://a.test/p".to_owned()
            },
            "a page is opened only when nothing better is offered"
        );
        assert_eq!(
            decide_unsubscribe(options(None, None, None)),
            UnsubscribePlan::NoLink,
            "no header means no link"
        );
    }

    #[test]
    fn block_uses_the_other_person_or_the_listed_sender_and_can_cover_the_domain() {
        let mut mail = conversation();
        mail.row_senders
            .insert(ThreadId(6), "Boss@Corp.Test".to_owned());
        let pattern =
            |thread, domain_wide| select_block_pattern(&mail, ANA, ThreadId(thread), domain_wide);
        assert_eq!(
            pattern(5, false).unwrap(),
            "kim@kite.test",
            "the sender's address is trimmed and lowercased"
        );
        assert_eq!(
            pattern(5, true).unwrap(),
            "@kite.test",
            "the whole domain is blocked on request"
        );
        assert_eq!(
            pattern(6, false).unwrap(),
            "boss@corp.test",
            "with nobody else in the conversation the row's sender is used"
        );
        assert_eq!(
            refusal(pattern(7, true)),
            "Sender has no domain to block",
            "a sender without an address has no domain"
        );
    }

    #[test]
    fn sender_threads_need_someone_else_in_a_conversation_of_this_account() {
        let mail = conversation().thread(AccountId(7), 9, None, vec![message(10, &["INBOX"])]);
        let sender =
            |account, thread| select_sender_email(&mail, account, ThreadId(thread)).unwrap();
        assert_eq!(
            sender(ANA, 5),
            Some(" Kim@Kite.Test ".to_owned()),
            "the other person's address is returned as stored"
        );
        for (account, thread) in [(ANA, 6), (ANA, 8), (ANA, 99), (AccountId(7), 9)] {
            assert_eq!(
                sender(account, thread),
                None,
                "no sender for my own mail, another account's thread, a missing thread or account"
            );
        }
    }

    #[test]
    fn a_created_or_existing_filter_blocks_and_a_missing_permission_asks_for_it() {
        let blocked = Ok(BlockResult::Blocked {
            from: "@kite.test".to_owned(),
        });
        let mapped = |outcome| map_block_outcome("@kite.test".to_owned(), outcome);
        assert_eq!(
            mapped(BlockOutcome::Created),
            blocked,
            "a new filter blocks"
        );
        assert_eq!(
            mapped(BlockOutcome::Duplicate),
            blocked,
            "an existing filter already blocks"
        );
        assert_eq!(
            mapped(BlockOutcome::MissingScope),
            Ok(BlockResult::NeedsPermission),
            "a missing permission is asked for"
        );
        assert_eq!(
            mapped(BlockOutcome::Failed("quota".to_owned())),
            Err(Refusal::other("quota")),
            "any other failure is reported in Gmail's words"
        );
    }
}
