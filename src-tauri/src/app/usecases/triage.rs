use std::collections::{BTreeMap, HashMap, HashSet};

use crate::app::contract::{ModifyAction, SnoozeChange};
use crate::app::effects::{
    AppError, Effect, Effects, LabelOp, MailView, ModifyThreads, StepOps, ThreadStep,
};
use crate::app::model::{
    AccountId, ActionNo, GmailMessageId, LabelDelta, LabelId, LabelSet, MessageChange,
    MessageFacts, MessageId, Millis, SnoozeEdit, SystemLabel, Thread, ThreadChange, ThreadId,
    ThreadModify, UndoEntryId, plan_modify,
};

use super::require_account;

struct Replay {
    repeated: HashSet<ThreadId>,
    state: HashMap<ThreadId, (Thread, Option<Millis>)>,
}

impl Replay {
    fn for_ids(ids: impl Iterator<Item = ThreadId>) -> Self {
        let mut once = HashSet::new();
        let mut repeated = HashSet::new();
        for id in ids {
            if !once.insert(id) {
                repeated.insert(id);
            }
        }
        Self {
            repeated,
            state: HashMap::new(),
        }
    }

    fn load<M: MailView>(
        &mut self,
        mail: &M,
        account: AccountId,
        thread: ThreadId,
    ) -> Result<Option<(Thread, Option<Millis>)>, M::Error> {
        if let Some(found) = self.state.remove(&thread) {
            return Ok(Some(found));
        }
        let Some(meta) = mail.thread_meta(thread)? else {
            return Ok(None);
        };
        if meta.account != account {
            return Ok(None);
        }
        Ok(Some((mail.thread(thread)?, meta.snooze_until)))
    }

    fn repeats(&self, thread: ThreadId) -> bool {
        self.repeated.contains(&thread)
    }

    fn keep(&mut self, id: ThreadId, thread: Thread, snooze: Option<Millis>) {
        if self.repeats(id) {
            self.state.insert(id, (thread, snooze));
        }
    }

    fn keep_written(
        &mut self,
        id: ThreadId,
        thread: Thread,
        labels: &[(MessageId, LabelSet)],
        snooze: Option<Millis>,
    ) {
        if !self.repeats(id) {
            return;
        }
        let mut messages = thread.into_messages();
        for (message, next) in labels {
            if let Some(msg) = messages.iter_mut().find(|m| m.id == *message) {
                msg.labels = next.clone();
            }
        }
        self.state.insert(id, (Thread::new(messages), snooze));
    }
}

pub fn modify<M: MailView>(
    mail: &M,
    n: ActionNo,
    m: ModifyAction,
) -> Result<Effects, AppError<M::Error>> {
    require_account(mail, m.account)?;
    let delta =
        LabelDelta::new(m.add, m.remove).map_err(|err| AppError::refuse(err.to_string()))?;
    let snooze_edit = m.snooze.map(|s| match s {
        SnoozeChange::Set(at) => SnoozeEdit::Set(at),
        SnoozeChange::Clear => SnoozeEdit::Clear,
    });
    let mut replay = Replay::for_ids(m.threads.iter().copied());
    let mut steps = Vec::new();
    let mut any_op = false;

    for tid in m.threads {
        let Some((thread, snooze_before)) = replay.load(mail, m.account, tid)? else {
            continue;
        };
        let change = plan_modify(
            ThreadModify {
                thread_id: tid,
                thread: &thread,
                kind: m.kind,
                snooze_before,
                snooze_edit,
            },
            &delta,
        );
        if change.is_noop() {
            replay.keep(tid, thread, snooze_before);
            continue;
        }
        let step = modify_step(thread, change, &delta, &mut replay);
        any_op |= step.ops != StepOps::None;
        steps.push(step);
    }

    let (add, remove) = delta.into_parts();
    let mut effects = Effects::new();
    effects.push(Effect::ModifyThreads(ModifyThreads {
        account: m.account,
        action: Some(n),
        add,
        remove,
        steps,
        undo: m.undoable.then_some(UndoEntryId(n.0)),
    }));
    if any_op {
        effects.push(Effect::KickOps(m.account));
    }
    effects.push(Effect::KickSnooze);
    effects.push(Effect::RefreshBadge);
    Ok(effects)
}

fn modify_step(
    thread: Thread,
    change: ThreadChange,
    delta: &LabelDelta,
    replay: &mut Replay,
) -> ThreadStep {
    let labels = label_writes(&thread, &change.messages);
    let includes_trashed = delta
        .remove()
        .iter()
        .any(|l| l.as_str() == SystemLabel::Trash.id() || l.as_str() == SystemLabel::Spam.id());
    let in_scope = |msg: &MessageFacts| !msg.is_draft && (includes_trashed || msg.is_live());
    let scoped =
        !labels.is_empty() && !delta.adds_unread_only() && thread.messages().iter().any(in_scope);
    let tid = change.thread;
    let write_snooze = change.snooze_after != change.snooze_before;

    let ops = if labels.is_empty() {
        replay.keep_written(tid, thread, &labels, change.snooze_after);
        StepOps::None
    } else if !scoped {
        replay.keep_written(tid, thread, &labels, change.snooze_after);
        StepOps::Changed
    } else if replay.repeats(tid) {
        let ids = thread
            .messages()
            .iter()
            .filter(|msg| in_scope(msg))
            .map(|msg| msg.gmail_id.clone())
            .collect();
        replay.keep_written(tid, thread, &labels, change.snooze_after);
        StepOps::Scope(ids)
    } else {
        StepOps::Scope(
            thread
                .into_messages()
                .into_iter()
                .filter(in_scope)
                .map(|msg| msg.gmail_id)
                .collect(),
        )
    };

    ThreadStep {
        change,
        labels,
        write_snooze,
        ops,
    }
}

fn label_writes(thread: &Thread, changes: &[MessageChange]) -> Vec<(MessageId, LabelSet)> {
    let by_id: HashMap<MessageId, &MessageFacts> =
        thread.messages().iter().map(|msg| (msg.id, msg)).collect();
    changes
        .iter()
        .filter_map(|mc| {
            by_id
                .get(&mc.message)
                .map(|msg| (msg.id, mc.apply(&msg.labels)))
        })
        .collect()
}

pub fn undo_modify<M: MailView>(
    mail: &M,
    account: AccountId,
    changes: Vec<ThreadChange>,
) -> Result<Effects, M::Error> {
    let mut replay = Replay::for_ids(changes.iter().map(|c| c.thread));
    let mut steps = Vec::new();
    let mut any_op = false;

    for change in changes {
        let tid = change.thread;
        let Some((thread, snooze_before)) = replay.load(mail, account, tid)? else {
            continue;
        };
        let snooze_after = change.snooze_undone(snooze_before);
        let (labels, reverted) = revert_messages(&thread, change.messages);
        let ops = revert_ops(&reverted);
        any_op |= ops != StepOps::None;
        replay.keep_written(tid, thread, &labels, snooze_after);
        steps.push(ThreadStep {
            change: ThreadChange {
                thread: tid,
                messages: reverted,
                snooze_before,
                snooze_after,
            },
            labels,
            write_snooze: true,
            ops,
        });
    }

    let mut effects = Effects::new();
    effects.push(Effect::ModifyThreads(ModifyThreads {
        account,
        action: None,
        add: Vec::new(),
        remove: Vec::new(),
        steps,
        undo: None,
    }));
    if any_op {
        effects.push(Effect::KickOps(account));
    }
    effects.push(Effect::KickSnooze);
    effects.push(Effect::RefreshBadge);
    Ok(effects)
}

fn revert_messages(
    thread: &Thread,
    changes: Vec<MessageChange>,
) -> (Vec<(MessageId, LabelSet)>, Vec<MessageChange>) {
    let by_id: HashMap<MessageId, &MessageFacts> =
        thread.messages().iter().map(|msg| (msg.id, msg)).collect();
    let mut labels = Vec::with_capacity(changes.len());
    let mut reverted = Vec::with_capacity(changes.len());
    for mc in changes {
        let Some(msg) = by_id.get(&mc.message) else {
            continue;
        };
        let Some(mut rev) = mc.reverted(&msg.labels) else {
            continue;
        };
        labels.push((msg.id, rev.apply(&msg.labels)));
        rev.added.sort();
        rev.removed.sort();
        reverted.push(rev);
    }
    (labels, reverted)
}

fn revert_ops(reverted: &[MessageChange]) -> StepOps {
    let mut groups: BTreeMap<(&[LabelId], &[LabelId]), Vec<&GmailMessageId>> = BTreeMap::new();
    for rev in reverted {
        groups
            .entry((rev.added.as_slice(), rev.removed.as_slice()))
            .or_default()
            .push(&rev.gmail_id);
    }
    if groups.is_empty() {
        return StepOps::None;
    }
    StepOps::Groups(
        groups
            .into_iter()
            .map(|((add, remove), ids)| LabelOp {
                gmail_msg_ids: ids.into_iter().cloned().collect(),
                add: add.to_vec(),
                remove: remove.to_vec(),
            })
            .collect(),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "create label unpacks the action's fields next to the view and the action number"
)]
pub fn create_label<M: MailView>(
    mail: &M,
    n: ActionNo,
    account: AccountId,
    id: LabelId,
    name: &str,
    apply: Option<ModifyAction>,
) -> Result<Effects, AppError<M::Error>> {
    require_account(mail, account)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AppError::refuse("Label name cannot be empty"));
    }
    let mut effects = Effects::new();
    effects.push(Effect::CreateLabel {
        account,
        action: n,
        id,
        name: trimmed.to_owned(),
    });
    effects.push(Effect::KickOps(account));
    if let Some(m) = apply {
        effects.append(modify(mail, n, m)?);
    }
    Ok(effects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::effects::Refusal;
    use crate::app::model::ModifyKind;
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, gmail, label, labels, message};

    fn action(kind: ModifyKind, threads: &[i64], add: &[&str], remove: &[&str]) -> ModifyAction {
        ModifyAction {
            account: ANA,
            kind,
            threads: threads.iter().map(|id| ThreadId(*id)).collect(),
            add: add.iter().map(|l| label(l)).collect(),
            remove: remove.iter().map(|l| label(l)).collect(),
            snooze: None,
            undoable: true,
        }
    }

    fn change(message: i64, added: &[&str], removed: &[&str]) -> MessageChange {
        MessageChange {
            message: MessageId(message),
            gmail_id: gmail(message),
            added: added.iter().map(|l| label(l)).collect(),
            removed: removed.iter().map(|l| label(l)).collect(),
        }
    }

    fn refusal<T: std::fmt::Debug>(
        result: Result<T, AppError<std::convert::Infallible>>,
    ) -> Refusal {
        match result {
            Err(AppError::Refusal(refusal)) => refusal,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn batch(effects: &Effects) -> &ModifyThreads {
        match effects.as_slice().first() {
            Some(Effect::ModifyThreads(batch)) => batch,
            other => panic!("expected the thread changes first, got {other:?}"),
        }
    }

    #[test]
    fn done_clears_inbox_on_each_message_and_sends_gmail_every_live_message_of_the_thread() {
        let mail = FakeMail::with_accounts().thread(
            ANA,
            5,
            None,
            vec![
                message(1, &["INBOX"]),
                message(2, &["SENT"]),
                message(3, &["INBOX", "UNREAD"]),
                message(4, &["TRASH"]),
                message(6, &["DRAFT"]),
            ],
        );
        let effects = modify(
            &mail,
            ActionNo(7),
            action(ModifyKind::Done, &[5], &[], &["INBOX"]),
        )
        .unwrap();
        assert_eq!(
            effects.as_slice(),
            [
                Effect::ModifyThreads(ModifyThreads {
                    account: ANA,
                    action: Some(ActionNo(7)),
                    add: Vec::new(),
                    remove: vec![label("INBOX")],
                    steps: vec![ThreadStep {
                        change: ThreadChange {
                            thread: ThreadId(5),
                            messages: vec![change(1, &[], &["INBOX"]), change(3, &[], &["INBOX"])],
                            snooze_before: None,
                            snooze_after: None,
                        },
                        labels: vec![
                            (MessageId(1), labels(&[])),
                            (MessageId(3), labels(&["UNREAD"])),
                        ],
                        write_snooze: false,
                        ops: StepOps::Scope(vec![gmail(1), gmail(2), gmail(3)]),
                    }],
                    undo: Some(UndoEntryId(7)),
                }),
                Effect::KickOps(ANA),
                Effect::KickSnooze,
                Effect::RefreshBadge,
            ],
            "the two inbox messages change; Gmail is told about every live message, not the trashed one or the draft"
        );
    }

    #[test]
    fn untrashing_reaches_trashed_messages_and_unread_reaches_only_the_latest_live_one() {
        let mail = FakeMail::with_accounts().thread(
            ANA,
            5,
            None,
            vec![
                message(1, &["TRASH"]),
                message(2, &[]),
                message(3, &["TRASH"]),
            ],
        );
        let restore = modify(
            &mail,
            ActionNo(1),
            action(ModifyKind::ReturnToInbox, &[5], &["INBOX"], &["TRASH"]),
        )
        .unwrap();
        assert_eq!(
            batch(&restore).steps[0].ops,
            StepOps::Scope(vec![gmail(1), gmail(2), gmail(3)]),
            "removing TRASH sends Gmail the trashed messages too"
        );

        let unread = modify(
            &mail,
            ActionNo(2),
            action(ModifyKind::Unread, &[5], &["UNREAD"], &[]),
        )
        .unwrap();
        let step = &batch(&unread).steps[0];
        assert_eq!(
            step.change.messages,
            [change(2, &["UNREAD"], &[])],
            "only the latest live message becomes unread"
        );
        assert_eq!(
            step.ops,
            StepOps::Changed,
            "Gmail is told about exactly the changed message"
        );
    }

    #[test]
    fn a_snooze_without_label_changes_writes_the_snooze_and_queues_nothing_for_gmail() {
        let mail = FakeMail::with_accounts().thread(ANA, 5, None, vec![message(1, &[])]);
        let mut snooze = action(ModifyKind::Snooze, &[5], &[], &["INBOX"]);
        snooze.snooze = Some(SnoozeChange::Set(Millis(900)));
        snooze.undoable = false;
        let effects = modify(&mail, ActionNo(3), snooze).unwrap();
        assert_eq!(
            effects.as_slice(),
            [
                Effect::ModifyThreads(ModifyThreads {
                    account: ANA,
                    action: Some(ActionNo(3)),
                    add: Vec::new(),
                    remove: vec![label("INBOX")],
                    steps: vec![ThreadStep {
                        change: ThreadChange {
                            thread: ThreadId(5),
                            messages: Vec::new(),
                            snooze_before: None,
                            snooze_after: Some(Millis(900)),
                        },
                        labels: Vec::new(),
                        write_snooze: true,
                        ops: StepOps::None,
                    }],
                    undo: None,
                }),
                Effect::KickSnooze,
                Effect::RefreshBadge,
            ],
            "the snooze is written, nothing is queued for Gmail and nothing can be undone"
        );
    }

    #[test]
    fn a_thread_listed_twice_is_planned_against_what_its_first_pass_wrote() {
        let mail = FakeMail::with_accounts().thread(ANA, 5, None, vec![message(1, &["INBOX"])]);

        let twice = modify(
            &mail,
            ActionNo(1),
            action(ModifyKind::Done, &[5, 5], &[], &["INBOX"]),
        )
        .unwrap();
        assert_eq!(
            batch(&twice).steps.len(),
            1,
            "the second pass finds INBOX already gone and changes nothing"
        );

        let toggle = modify(
            &mail,
            ActionNo(2),
            action(ModifyKind::Label, &[5, 5], &["L_work"], &["L_work"]),
        )
        .unwrap();
        let steps = &batch(&toggle).steps;
        assert_eq!(
            steps
                .iter()
                .map(|step| (step.change.messages.clone(), step.labels.clone()))
                .collect::<Vec<_>>(),
            [
                (
                    vec![change(1, &["L_work"], &[])],
                    vec![(MessageId(1), labels(&["INBOX", "L_work"]))]
                ),
                (
                    vec![change(1, &[], &["L_work"])],
                    vec![(MessageId(1), labels(&["INBOX"]))]
                ),
            ],
            "a label both added and removed is added by the first pass and removed by the second"
        );
    }

    #[test]
    fn threads_of_another_account_and_missing_threads_are_skipped_and_bad_requests_refused() {
        let mail = FakeMail::with_accounts()
            .thread(BEN, 8, None, vec![message(1, &["INBOX"])])
            .thread(ANA, 5, None, vec![message(2, &[])]);
        let effects = modify(
            &mail,
            ActionNo(1),
            action(ModifyKind::Done, &[8, 99, 5], &[], &["INBOX"]),
        )
        .unwrap();
        assert_eq!(
            effects.as_slice()[1..],
            [Effect::KickSnooze, Effect::RefreshBadge],
            "nothing is queued when no thread changes"
        );
        assert!(
            batch(&effects).steps.is_empty(),
            "another account's thread, a missing thread and an unchanged thread give no step"
        );

        let mut stranger = action(ModifyKind::Done, &[5], &[], &["INBOX"]);
        stranger.account = AccountId(9);
        assert_eq!(
            refusal(modify(&mail, ActionNo(2), stranger)).message,
            "That account is no longer in Supermonkey",
            "an unknown account is refused"
        );
        assert_eq!(
            refusal(modify(
                &mail,
                ActionNo(3),
                action(ModifyKind::Unread, &[5], &["UNREAD", "STARRED"], &[]),
            ))
            .message,
            "UNREAD can't be mixed with other label changes",
            "UNREAD together with another label is refused"
        );
    }

    #[test]
    fn undo_reverts_only_what_still_holds_and_groups_gmail_changes_by_label_set() {
        let mail = FakeMail::with_accounts().thread(
            ANA,
            5,
            None,
            vec![message(1, &[]), message(3, &["INBOX"])],
        );
        let recorded = ThreadChange {
            thread: ThreadId(5),
            messages: vec![
                change(1, &[], &["INBOX"]),
                change(3, &[], &["UNREAD", "INBOX"]),
                change(4, &[], &["INBOX"]),
            ],
            snooze_before: Some(Millis(100)),
            snooze_after: None,
        };
        let effects = undo_modify(&mail, ANA, vec![recorded]).unwrap();
        assert_eq!(
            effects.as_slice(),
            [
                Effect::ModifyThreads(ModifyThreads {
                    account: ANA,
                    action: None,
                    add: Vec::new(),
                    remove: Vec::new(),
                    steps: vec![ThreadStep {
                        change: ThreadChange {
                            thread: ThreadId(5),
                            messages: vec![change(1, &["INBOX"], &[]), change(3, &["UNREAD"], &[])],
                            snooze_before: None,
                            snooze_after: Some(Millis(100)),
                        },
                        labels: vec![
                            (MessageId(1), labels(&["INBOX"])),
                            (MessageId(3), labels(&["INBOX", "UNREAD"])),
                        ],
                        write_snooze: true,
                        ops: StepOps::Groups(vec![
                            LabelOp {
                                gmail_msg_ids: vec![gmail(1)],
                                add: vec![label("INBOX")],
                                remove: Vec::new(),
                            },
                            LabelOp {
                                gmail_msg_ids: vec![gmail(3)],
                                add: vec![label("UNREAD")],
                                remove: Vec::new(),
                            },
                        ]),
                    }],
                    undo: None,
                }),
                Effect::KickOps(ANA),
                Effect::KickSnooze,
                Effect::RefreshBadge,
            ],
            "INBOX returns only where it is still missing, the deleted message is skipped, the snooze comes back"
        );
    }

    #[test]
    fn undo_leaves_a_snooze_that_changed_since_and_still_rederives_an_unchanged_thread() {
        let mail = FakeMail::with_accounts().thread(
            ANA,
            5,
            Some(Millis(777)),
            vec![message(1, &["INBOX"])],
        );
        let recorded = ThreadChange {
            thread: ThreadId(5),
            messages: vec![change(1, &[], &["INBOX"])],
            snooze_before: Some(Millis(100)),
            snooze_after: None,
        };
        let effects = undo_modify(&mail, ANA, vec![recorded]).unwrap();
        assert_eq!(
            effects.as_slice(),
            [
                Effect::ModifyThreads(ModifyThreads {
                    account: ANA,
                    action: None,
                    add: Vec::new(),
                    remove: Vec::new(),
                    steps: vec![ThreadStep {
                        change: ThreadChange {
                            thread: ThreadId(5),
                            messages: Vec::new(),
                            snooze_before: Some(Millis(777)),
                            snooze_after: Some(Millis(777)),
                        },
                        labels: Vec::new(),
                        write_snooze: true,
                        ops: StepOps::None,
                    }],
                    undo: None,
                }),
                Effect::KickSnooze,
                Effect::RefreshBadge,
            ],
            "a snooze set since the action stays, and the thread is still written and derived"
        );
    }

    #[test]
    fn create_label_trims_the_name_then_applies_it_and_is_refused_as_a_whole() {
        let mail = FakeMail::with_accounts().thread(ANA, 5, None, vec![message(1, &["INBOX"])]);
        let effects = create_label(
            &mail,
            ActionNo(4),
            ANA,
            label("local-1"),
            "  Work  ",
            Some(action(ModifyKind::Label, &[5], &["local-1"], &[])),
        )
        .unwrap();
        assert_eq!(
            effects.as_slice()[..2],
            [
                Effect::CreateLabel {
                    account: ANA,
                    action: ActionNo(4),
                    id: label("local-1"),
                    name: "Work".to_owned(),
                },
                Effect::KickOps(ANA),
            ],
            "the label is created with its trimmed name before it is applied"
        );
        assert_eq!(
            batch(&Effects::from(effects.as_slice()[2..].to_vec())).steps[0].labels,
            [(MessageId(1), labels(&["INBOX", "local-1"]))],
            "then the new label is applied to the conversation"
        );

        assert_eq!(
            refusal(create_label(
                &mail,
                ActionNo(5),
                ANA,
                label("local-2"),
                "   ",
                None
            ))
            .message,
            "Label name cannot be empty",
            "a blank name is refused"
        );
        assert_eq!(
            refusal(create_label(
                &mail,
                ActionNo(6),
                ANA,
                label("local-3"),
                "Later",
                Some(action(
                    ModifyKind::Unread,
                    &[5],
                    &["UNREAD", "local-3"],
                    &[]
                )),
            ))
            .message,
            "UNREAD can't be mixed with other label changes",
            "a refused application refuses the label too"
        );
    }
}
