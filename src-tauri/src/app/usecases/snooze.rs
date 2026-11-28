use crate::app::effects::{Effect, Effects, MailView, ModifyThreads, StepOps, ThreadStep};
use crate::app::model::{Millis, SystemLabel, ThreadChange};

pub fn wake_due_snoozes<M: MailView>(mail: &M, now: Millis) -> Result<(usize, Effects), M::Error> {
    let mut effects = Effects::new();
    let mut woken = 0usize;
    for (account, tid) in mail.due_snoozes(now)? {
        let thread = mail.thread(tid)?;
        let snooze_before = mail.thread_meta(tid)?.and_then(|meta| meta.snooze_until);
        let mut labels = Vec::new();
        let mut gmail_msg_ids = Vec::new();
        for msg in thread.into_messages() {
            if !msg.is_draft
                && !msg.labels.has(SystemLabel::Trash)
                && !msg.labels.has(SystemLabel::Spam)
                && !msg.labels.has(SystemLabel::Inbox)
            {
                labels.push((msg.id, msg.labels.and(&[SystemLabel::Inbox.label_id()])));
                gmail_msg_ids.push(msg.gmail_id);
            }
        }
        let queued = !gmail_msg_ids.is_empty();
        effects.push(Effect::ModifyThreads(ModifyThreads {
            account,
            action: None,
            add: vec![SystemLabel::Inbox.label_id()],
            remove: Vec::new(),
            steps: vec![ThreadStep {
                change: ThreadChange {
                    thread: tid,
                    messages: Vec::new(),
                    snooze_before,
                    snooze_after: None,
                },
                labels,
                write_snooze: true,
                ops: if queued {
                    StepOps::Scope(gmail_msg_ids)
                } else {
                    StepOps::None
                },
            }],
            undo: None,
        }));
        if queued {
            effects.push(Effect::KickOps(account));
        }
        woken += 1;
    }
    if woken > 0 {
        effects.push(Effect::RefreshBadge);
    }
    Ok((woken, effects))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{AccountId, LabelSet, MessageId, ThreadId};
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, gmail, label, labels, message};

    fn woken_thread(
        account: AccountId,
        thread: i64,
        snooze_before: Option<Millis>,
        labels: Vec<(MessageId, LabelSet)>,
        ops: StepOps,
    ) -> Effect {
        Effect::ModifyThreads(ModifyThreads {
            account,
            action: None,
            add: vec![label("INBOX")],
            remove: Vec::new(),
            steps: vec![ThreadStep {
                change: ThreadChange {
                    thread: ThreadId(thread),
                    messages: Vec::new(),
                    snooze_before,
                    snooze_after: None,
                },
                labels,
                write_snooze: true,
                ops,
            }],
            undo: None,
        })
    }

    #[test]
    fn a_due_thread_returns_to_the_inbox_on_its_live_messages_and_loses_its_snooze() {
        let mut mail = FakeMail::with_accounts()
            .thread(
                ANA,
                5,
                Some(Millis(50)),
                vec![
                    message(1, &["STARRED"]),
                    message(2, &["TRASH"]),
                    message(3, &["INBOX"]),
                    message(4, &["DRAFT"]),
                    message(6, &["SPAM"]),
                ],
            )
            .thread(BEN, 8, Some(Millis(60)), vec![message(7, &["INBOX"])]);
        mail.due = vec![(ANA, ThreadId(5)), (BEN, ThreadId(8))];

        let (woken, effects) = wake_due_snoozes(&mail, Millis(100)).unwrap();
        assert_eq!(woken, 2, "both due threads are woken");
        assert_eq!(
            effects.as_slice(),
            [
                woken_thread(
                    ANA,
                    5,
                    Some(Millis(50)),
                    vec![(MessageId(1), labels(&["INBOX", "STARRED"]))],
                    StepOps::Scope(vec![gmail(1)]),
                ),
                Effect::KickOps(ANA),
                woken_thread(BEN, 8, Some(Millis(60)), Vec::new(), StepOps::None),
                Effect::RefreshBadge,
            ],
            "only the live message outside the inbox gains INBOX; a thread already in the inbox just loses its snooze"
        );
    }

    #[test]
    fn nothing_due_changes_nothing() {
        let (woken, effects) = wake_due_snoozes(&FakeMail::with_accounts(), Millis(100)).unwrap();
        assert_eq!(woken, 0, "no thread is woken");
        assert!(effects.as_slice().is_empty(), "and nothing is written");
    }
}
