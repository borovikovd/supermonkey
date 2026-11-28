use crate::app::contract::SubKey;
use crate::app::effects::{Effect, Effects, MailView};
use crate::app::model::{NoticeId, SubId};

pub fn subscribe<M: MailView>(mail: &M, sub: SubId, key: SubKey) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    match &key {
        SubKey::Conversation { thread, .. } => {
            if let Some(meta) = mail.thread_meta(*thread)? {
                effects.push(Effect::OpenConversation {
                    account: meta.account,
                    thread: *thread,
                });
            }
        }
        SubKey::List { account, view } if view.has_gmail_listing() => {
            effects.push(Effect::SubscribeList {
                sub: sub.clone(),
                account: *account,
                key: key.clone(),
            });
        }
        SubKey::Search { account, .. } => {
            effects.push(Effect::SubscribeList {
                sub: sub.clone(),
                account: *account,
                key: key.clone(),
            });
        }
        SubKey::Composer { draft } => {
            if let Some(rec) = mail.draft(draft)? {
                if rec.lifecycle.waits_for.is_some()
                    && let Some(thread) = rec.thread
                {
                    effects.push(Effect::OpenConversation {
                        account: rec.account,
                        thread,
                    });
                }
                if rec.needs_carried_download() {
                    effects.push(Effect::EnsureDraftAttachments {
                        account: rec.account,
                        draft: rec.id,
                    });
                }
            }
        }
        SubKey::App | SubKey::Account { .. } | SubKey::List { .. } => {}
    }
    effects.push(Effect::StageSubscribe { sub, key });
    Ok(effects)
}

#[must_use]
pub fn unsubscribe(sub: SubId) -> Effects {
    vec![
        Effect::StageUnsubscribe(sub.clone()),
        Effect::Unsubscribe(sub),
    ]
    .into()
}

#[must_use]
pub fn more_results(sub: SubId) -> Effects {
    vec![Effect::MoreResults { sub }].into()
}

#[must_use]
pub fn ack_notice(notice: NoticeId) -> Effects {
    vec![Effect::DeleteNotice(notice)].into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{AccountId, DraftAttachmentItem, DraftId, DraftWait, ThreadId, View};
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, draft, message};

    fn sub(id: &str) -> SubId {
        SubId(id.to_owned())
    }

    fn staged(id: &str, key: SubKey) -> Effect {
        Effect::StageSubscribe { sub: sub(id), key }
    }

    #[test]
    fn opening_a_conversation_asks_for_it_only_when_the_thread_is_known() {
        let mail = FakeMail::with_accounts().thread(BEN, 8, None, vec![message(1, &[])]);
        let key = |thread| SubKey::Conversation {
            thread: ThreadId(thread),
            trash_mode: false,
            open: true,
        };
        assert_eq!(
            subscribe(&mail, sub("s1"), key(8)).unwrap().as_slice(),
            [
                Effect::OpenConversation {
                    account: BEN,
                    thread: ThreadId(8),
                },
                staged("s1", key(8)),
            ],
            "a known thread is opened for its own account"
        );
        assert_eq!(
            subscribe(&mail, sub("s1"), key(9)).unwrap().as_slice(),
            [staged("s1", key(9))],
            "an unknown thread is only subscribed"
        );
    }

    #[test]
    fn lists_with_a_gmail_listing_and_searches_ask_gmail_and_local_lists_do_not() {
        let mail = FakeMail::with_accounts();
        let list = |view| SubKey::List { account: ANA, view };
        let listed = |key: SubKey| {
            vec![
                Effect::SubscribeList {
                    sub: sub("s2"),
                    account: ANA,
                    key: key.clone(),
                },
                staged("s2", key),
            ]
        };
        assert_eq!(
            subscribe(&mail, sub("s2"), list(View::Done))
                .unwrap()
                .as_slice(),
            listed(list(View::Done)),
            "Done lists from Gmail"
        );
        let search = SubKey::Search {
            account: ANA,
            query: "zebra".to_owned(),
        };
        assert_eq!(
            subscribe(&mail, sub("s2"), search.clone())
                .unwrap()
                .as_slice(),
            listed(search),
            "a search asks Gmail"
        );
        for key in [
            list(View::Inbox),
            SubKey::App,
            SubKey::Account {
                account: AccountId(1),
            },
        ] {
            assert_eq!(
                subscribe(&mail, sub("s2"), key.clone()).unwrap().as_slice(),
                [staged("s2", key)],
                "a local subscription asks Gmail nothing"
            );
        }
    }

    #[test]
    fn a_composer_fetches_the_body_it_waits_for_and_the_attachments_it_carries() {
        let mut waiting = draft("d1", ANA);
        waiting.thread = Some(ThreadId(5));
        waiting.lifecycle.waits_for = Some(DraftWait::TargetBody);
        waiting.attachments = vec![DraftAttachmentItem {
            id: "a1".to_owned(),
            filename: "a.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            size: 3,
            path: None,
            source: None,
            gmail_att_id: Some(crate::app::model::GmailAttachmentId("ga1".to_owned())),
            added: None,
        }];
        let mut mail = FakeMail::with_accounts();
        mail.drafts = vec![waiting, draft("d2", ANA)];
        let key = |id: &str| SubKey::Composer {
            draft: DraftId(id.to_owned()),
        };
        assert_eq!(
            subscribe(&mail, sub("s3"), key("d1")).unwrap().as_slice(),
            [
                Effect::OpenConversation {
                    account: ANA,
                    thread: ThreadId(5),
                },
                Effect::EnsureDraftAttachments {
                    account: ANA,
                    draft: DraftId("d1".to_owned()),
                },
                staged("s3", key("d1")),
            ],
            "the waited-for conversation is opened and the carried file is fetched"
        );
        for id in ["d2", "missing"] {
            assert_eq!(
                subscribe(&mail, sub("s3"), key(id)).unwrap().as_slice(),
                [staged("s3", key(id))],
                "a complete or missing draft needs nothing fetched"
            );
        }
    }

    #[test]
    fn unsubscribe_more_results_and_ack_are_one_step_each() {
        assert_eq!(
            unsubscribe(sub("s4")).as_slice(),
            [
                Effect::StageUnsubscribe(sub("s4")),
                Effect::Unsubscribe(sub("s4")),
            ],
            "unsubscribe drops the subscription and stops its listing"
        );
        assert_eq!(
            more_results(sub("s4")).as_slice(),
            [Effect::MoreResults { sub: sub("s4") }],
            "more results asks the listing for its next page"
        );
        assert_eq!(
            ack_notice(NoticeId(3)).as_slice(),
            [Effect::DeleteNotice(NoticeId(3))],
            "acknowledging a notice deletes it"
        );
    }
}
