use std::collections::HashSet;

use crate::app::model::{AccountId, Millis, NewMailAlert, Notification, ThreadId};

pub const NOTIFICATION_CLICK_WINDOW_MS: i64 = 30_000;
const SUMMARY_ABOVE: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotifyModel {
    pub focused: bool,
    pub last_alert: Option<(Millis, AccountId, Option<ThreadId>)>,
}

impl NotifyModel {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            focused: true,
            last_alert: None,
        }
    }
}

impl Default for NotifyModel {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub enum NotifyEvent<'a> {
    NewMail {
        account: AccountId,
        email: String,
        items: Vec<NewMailAlert>,
        open_threads: &'a HashSet<ThreadId>,
        muted: bool,
    },
    AlertShown {
        account: AccountId,
        thread: Option<ThreadId>,
        now: Millis,
    },
    FocusChanged {
        focused: bool,
        now: Millis,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyEffect {
    Show(Notification),
    AlertShown {
        account: AccountId,
        thread: Option<ThreadId>,
    },
    OpenTarget {
        account: AccountId,
        thread: Option<ThreadId>,
    },
}

#[must_use]
pub fn update(mut model: NotifyModel, event: NotifyEvent<'_>) -> (NotifyModel, Vec<NotifyEffect>) {
    let effects = match event {
        NotifyEvent::NewMail {
            account,
            email,
            items,
            open_threads,
            muted,
        } => {
            if muted {
                Vec::new()
            } else {
                let visible = items
                    .into_iter()
                    .filter(|item| !(model.focused && open_threads.contains(&item.thread_id)))
                    .collect();
                announce(account, email, visible)
            }
        }
        NotifyEvent::AlertShown {
            account,
            thread,
            now,
        } => {
            if !model.focused {
                model.last_alert = Some((now, account, thread));
            }
            Vec::new()
        }
        NotifyEvent::FocusChanged { focused, now } => {
            let was_focused = std::mem::replace(&mut model.focused, focused);
            let taken = if focused && !was_focused {
                model.last_alert.take()
            } else {
                None
            };
            match taken {
                Some((at, account, thread))
                    if now.0.saturating_sub(at.0) <= NOTIFICATION_CLICK_WINDOW_MS =>
                {
                    vec![NotifyEffect::OpenTarget { account, thread }]
                }
                Some(_) | None => Vec::new(),
            }
        }
    };
    (model, effects)
}

fn announce(account: AccountId, email: String, visible: Vec<NewMailAlert>) -> Vec<NotifyEffect> {
    if visible.is_empty() {
        return Vec::new();
    }
    if visible.len() > SUMMARY_ABOVE {
        let body = format!("New mail in {email}");
        return vec![
            NotifyEffect::Show(Notification {
                account: email,
                thread: None,
                title: format!("{} new messages", visible.len()),
                body,
            }),
            NotifyEffect::AlertShown {
                account,
                thread: None,
            },
        ];
    }
    let mut effects = Vec::with_capacity(visible.len() + 1);
    let mut last_thread = None;
    let last_idx = visible.len() - 1;
    let mut email = Some(email);
    for (idx, item) in visible.into_iter().enumerate() {
        let acct_email = if idx == last_idx {
            email.take().unwrap_or_default()
        } else {
            email.clone().unwrap_or_default()
        };
        let body = if item.snippet.is_empty() {
            format!("{} — {acct_email}", item.subject)
        } else {
            format!("{} — {} ({acct_email})", item.subject, item.snippet)
        };
        effects.push(NotifyEffect::Show(Notification {
            account: acct_email,
            thread: Some(item.thread_id),
            title: item.sender,
            body,
        }));
        last_thread = Some(item.thread_id);
    }
    effects.push(NotifyEffect::AlertShown {
        account,
        thread: last_thread,
    });
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::GmailThreadId;

    const ANA: AccountId = AccountId(1);

    fn alert(thread: i64, snippet: &str) -> NewMailAlert {
        NewMailAlert {
            thread_id: ThreadId(thread),
            gmail_thread_id: GmailThreadId(format!("gt-{thread}")),
            sender: format!("Sender {thread}"),
            subject: format!("Subject {thread}"),
            snippet: snippet.to_owned(),
        }
    }

    fn new_mail(
        items: Vec<NewMailAlert>,
        open_threads: &HashSet<ThreadId>,
        muted: bool,
    ) -> NotifyEvent<'_> {
        NotifyEvent::NewMail {
            account: ANA,
            email: "ana@acme.test".to_owned(),
            items,
            open_threads,
            muted,
        }
    }

    fn unfocused() -> NotifyModel {
        NotifyModel {
            focused: false,
            last_alert: None,
        }
    }

    #[test]
    fn up_to_three_new_messages_each_get_a_notification_then_the_last_is_reported() {
        let none = HashSet::new();
        let (model, effects) = update(
            unfocused(),
            new_mail(vec![alert(7, "Hello there"), alert(8, "")], &none, false),
        );
        assert_eq!(model, unfocused(), "new mail alone changes no state");
        assert_eq!(
            effects,
            [
                NotifyEffect::Show(Notification {
                    account: "ana@acme.test".to_owned(),
                    thread: Some(ThreadId(7)),
                    title: "Sender 7".to_owned(),
                    body: "Subject 7 — Hello there (ana@acme.test)".to_owned(),
                }),
                NotifyEffect::Show(Notification {
                    account: "ana@acme.test".to_owned(),
                    thread: Some(ThreadId(8)),
                    title: "Sender 8".to_owned(),
                    body: "Subject 8 — ana@acme.test".to_owned(),
                }),
                NotifyEffect::AlertShown {
                    account: ANA,
                    thread: Some(ThreadId(8)),
                },
            ],
            "one notification per message, then the last thread is reported"
        );
    }

    #[test]
    fn more_than_three_new_messages_collapse_into_one_summary_without_a_thread() {
        let none = HashSet::new();
        let items = vec![alert(1, "a"), alert(2, "b"), alert(3, "c"), alert(4, "d")];
        let (_, effects) = update(unfocused(), new_mail(items, &none, false));
        assert_eq!(
            effects,
            [
                NotifyEffect::Show(Notification {
                    account: "ana@acme.test".to_owned(),
                    thread: None,
                    title: "4 new messages".to_owned(),
                    body: "New mail in ana@acme.test".to_owned(),
                }),
                NotifyEffect::AlertShown {
                    account: ANA,
                    thread: None,
                },
            ],
            "four messages become one summary that opens no thread"
        );
    }

    #[test]
    fn muted_accounts_empty_polls_and_open_threads_while_focused_stay_silent() {
        let none = HashSet::new();
        let open = HashSet::from([ThreadId(7)]);
        assert!(
            update(unfocused(), new_mail(vec![alert(7, "x")], &none, true))
                .1
                .is_empty(),
            "a muted account shows nothing"
        );
        assert!(
            update(unfocused(), new_mail(Vec::new(), &none, false))
                .1
                .is_empty(),
            "no new mail shows nothing"
        );
        assert!(
            update(
                NotifyModel::new(),
                new_mail(vec![alert(7, "x")], &open, false)
            )
            .1
            .is_empty(),
            "mail in the open conversation shows nothing while the window is focused"
        );
        let (_, effects) = update(unfocused(), new_mail(vec![alert(7, "x")], &open, false));
        assert_eq!(
            effects.len(),
            2,
            "the same mail does notify when the window is not focused"
        );
        let (_, effects) = update(
            NotifyModel::new(),
            new_mail(vec![alert(7, "x"), alert(9, "y")], &open, false),
        );
        assert_eq!(
            effects.last(),
            Some(&NotifyEffect::AlertShown {
                account: ANA,
                thread: Some(ThreadId(9)),
            }),
            "only the other conversation notifies while focused"
        );
    }

    #[test]
    fn a_shown_alert_opens_its_thread_when_focus_returns_within_thirty_seconds() {
        let shown = NotifyEvent::AlertShown {
            account: ANA,
            thread: Some(ThreadId(7)),
            now: Millis(1_000),
        };
        let (model, _) = update(unfocused(), shown);
        assert_eq!(
            model.last_alert,
            Some((Millis(1_000), ANA, Some(ThreadId(7)))),
            "an alert shown while unfocused is remembered"
        );

        let (after, effects) = update(
            model,
            NotifyEvent::FocusChanged {
                focused: true,
                now: Millis(31_000),
            },
        );
        assert_eq!(
            effects,
            [NotifyEffect::OpenTarget {
                account: ANA,
                thread: Some(ThreadId(7)),
            }],
            "focus exactly thirty seconds later opens the thread"
        );
        assert_eq!(after.last_alert, None, "the alert is used once");

        let (after, effects) = update(
            model,
            NotifyEvent::FocusChanged {
                focused: true,
                now: Millis(31_001),
            },
        );
        assert!(effects.is_empty(), "a later focus opens nothing");
        assert_eq!(
            after.last_alert, None,
            "a stale alert is dropped all the same"
        );

        let (kept, effects) = update(
            model,
            NotifyEvent::FocusChanged {
                focused: false,
                now: Millis(2_000),
            },
        );
        assert!(effects.is_empty(), "losing focus again opens nothing");
        assert_eq!(kept.last_alert, model.last_alert, "and keeps the alert");
    }

    #[test]
    fn focus_gained_before_the_alert_is_reported_shown_leaves_nothing_to_open() {
        let none = HashSet::new();
        let (model, effects) = update(unfocused(), new_mail(vec![alert(7, "x")], &none, false));
        assert_eq!(effects.len(), 2, "one notification and its report");
        let (focused, _) = update(
            model,
            NotifyEvent::FocusChanged {
                focused: true,
                now: Millis(1_000),
            },
        );
        let (after, _) = update(
            focused,
            NotifyEvent::AlertShown {
                account: ANA,
                thread: Some(ThreadId(7)),
                now: Millis(1_000),
            },
        );
        assert_eq!(
            after.last_alert, None,
            "an alert reported after focus returned is not remembered"
        );
        let (blurred, _) = update(
            after,
            NotifyEvent::FocusChanged {
                focused: false,
                now: Millis(1_500),
            },
        );
        let (_, effects) = update(
            blurred,
            NotifyEvent::FocusChanged {
                focused: true,
                now: Millis(2_000),
            },
        );
        assert!(effects.is_empty(), "the next focus opens nothing");
    }
}
