use std::collections::HashSet;

use parking_lot::Mutex;

use crate::app::model::{AccountId, NewMailAlert, SettingKey, ThreadId};
use crate::app::usecases::notify::{NotifyEffect, NotifyEvent, NotifyModel, update};
use crate::infra::store::{ReadPool, StoreError};

use super::Platform;
use super::runtime::Clock;

#[derive(Debug)]
pub(crate) struct NotificationTracker {
    model: Mutex<NotifyModel>,
}

impl Default for NotificationTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationTracker {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            model: Mutex::new(NotifyModel::new()),
        }
    }

    fn step(&self, event: NotifyEvent<'_>) -> Vec<NotifyEffect> {
        let mut model = self.model.lock();
        let (next, effects) = update(*model, event);
        *model = next;
        effects
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "notification dispatch evaluates open threads, mute flag, focus state, clock, and platform"
    )]
    pub(crate) fn notify_new_mail(
        &self,
        account: AccountId,
        email: String,
        items: Vec<NewMailAlert>,
        open_threads: &HashSet<ThreadId>,
        muted: bool,
        clock: &Clock,
        platform: &dyn Platform,
    ) {
        let effects = self.step(NotifyEvent::NewMail {
            account,
            email,
            items,
            open_threads,
            muted,
        });
        for effect in effects {
            match effect {
                NotifyEffect::Show(notification) => platform.notify(notification),
                NotifyEffect::AlertShown { account, thread } => {
                    drop(self.step(NotifyEvent::AlertShown {
                        account,
                        thread,
                        now: clock.now(),
                    }));
                }
                NotifyEffect::OpenTarget { .. } => {}
            }
        }
    }

    pub(crate) fn set_focused(
        &self,
        focused: bool,
        clock: &Clock,
    ) -> Option<(AccountId, Option<ThreadId>)> {
        self.step(NotifyEvent::FocusChanged {
            focused,
            now: clock.now(),
        })
        .into_iter()
        .find_map(|effect| match effect {
            NotifyEffect::OpenTarget { account, thread } => Some((account, thread)),
            NotifyEffect::Show(_) | NotifyEffect::AlertShown { .. } => None,
        })
    }
}

pub(crate) fn refresh_badge(pool: &ReadPool, platform: &dyn Platform) {
    let total = pool
        .with(|db| {
            let mut sum = 0u32;
            for acct in db.accounts()? {
                if !db.setting_is_on(Some(acct.id), SettingKey::Muted)? {
                    sum = sum.saturating_add(db.inbox_unread(acct.id)?);
                }
            }
            Ok::<_, StoreError>(sum)
        })
        .unwrap_or(0);
    platform.set_badge(total);
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::app::model::{Millis, Notification};
    use crate::infra::engine::CoreError;

    struct FocusOnNotify {
        tracker: Arc<NotificationTracker>,
        clock: Clock,
    }

    impl Platform for FocusOnNotify {
        fn open_url(&self, _url: &str) -> Result<(), CoreError> {
            Ok(())
        }

        fn open_file(&self, _path: &Path) -> Result<(), CoreError> {
            Ok(())
        }

        fn notify(&self, _notification: Notification) {
            let _ = self.tracker.set_focused(true, &self.clock);
        }

        fn set_badge(&self, _count: u32) {}
    }

    #[test]
    fn focus_gained_during_platform_notify_does_not_leave_stale_last_alert() {
        let clock = Clock::manual(Millis(1_000));
        let tracker = Arc::new(NotificationTracker::new());
        let _ = tracker.set_focused(false, &clock);
        let platform = FocusOnNotify {
            tracker: Arc::clone(&tracker),
            clock: clock.clone(),
        };
        let alert = NewMailAlert {
            thread_id: ThreadId(42),
            gmail_thread_id: crate::app::model::GmailThreadId("gt-42".to_owned()),
            sender: "Bob".to_owned(),
            subject: "Hi".to_owned(),
            snippet: "Body".to_owned(),
        };
        tracker.notify_new_mail(
            AccountId(1),
            "ana@acme.test".to_owned(),
            vec![alert],
            &HashSet::new(),
            false,
            &clock,
            &platform,
        );
        let _ = tracker.set_focused(false, &clock);
        assert_eq!(
            tracker.set_focused(true, &clock),
            None,
            "focus gained during platform.notify must not record a stale last_alert"
        );
    }
}
