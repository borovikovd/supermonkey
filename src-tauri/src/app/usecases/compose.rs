use std::collections::{HashMap, HashSet};

use crate::app::contract::{DraftAttachment, DraftSave};
use crate::app::effects::{AppError, DraftStart, Effect, Effects, MailView};
use crate::app::model::{
    AccountId, ActionNo, DraftAttachmentItem, DraftId, DraftRecord, GmailMessageId, Millis,
    NoticeKind, OutboxId, OutboxItem, OutboxState, Rev, SystemLabel, UndoEntryId, is_valid_email,
};

use super::outbox::{OutboxCommand, OutboxEvent, OutboxNotice, OutboxSnapshot, step};
use super::require_account;

pub const SEND_DELAY_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sweep {
    Reset,
    Launch,
}

pub fn validate_sendable(draft: &DraftRecord) -> Result<(), String> {
    let total = draft.to.len() + draft.cc.len() + draft.bcc.len();
    if total == 0 {
        return Err("Add a recipient".to_owned());
    }
    let mut bad = Vec::new();
    for addr in draft.to.iter().chain(&draft.cc).chain(&draft.bcc) {
        if !is_valid_email(&addr.email) {
            bad.push(addr.email.as_str());
        }
    }
    if bad.len() == 1 {
        return Err(format!("Not sent: {} isn't a valid email address", bad[0]));
    }
    if bad.len() > 1 {
        return Err(format!("Fix these addresses: {}", bad.join(", ")));
    }
    if let Some(from) = &draft.from
        && !is_valid_email(&from.email)
    {
        return Err(format!(
            "Not sent: {} isn't a valid email address",
            from.email
        ));
    }
    Ok(())
}

#[must_use]
pub fn merge_attachments(
    existing: Vec<DraftAttachmentItem>,
    incoming: Vec<DraftAttachment>,
    incoming_rev: Rev,
) -> Vec<DraftAttachmentItem> {
    let mut slots: Vec<Option<DraftAttachmentItem>> = existing.into_iter().map(Some).collect();
    let mut index_by_id: HashMap<String, usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.as_ref().map(|a| (a.id.clone(), i)))
        .collect();
    let mut out = Vec::with_capacity(incoming.len());
    let mut seen: HashSet<String> = HashSet::new();

    for item in incoming {
        if seen.contains(&item.id) {
            continue;
        }
        if let Some(idx) = index_by_id.remove(&item.id)
            && let Some(prev) = slots[idx].take()
        {
            seen.insert(item.id);
            out.push(prev);
        } else {
            seen.insert(item.id.clone());
            out.push(DraftAttachmentItem {
                id: item.id,
                filename: item.filename,
                mime_type: item.mime_type,
                size: item.size,
                path: item.path,
                source: item.source,
                gmail_att_id: None,
                added: None,
            });
        }
    }
    for prev in slots.into_iter().flatten() {
        if !seen.contains(&prev.id) && prev.added.is_some_and(|a| a > incoming_rev) {
            out.push(prev);
        }
    }
    out
}

pub fn is_untouched<M: MailView>(mail: &M, draft: &DraftRecord) -> bool {
    draft.lifecycle.is_untouched(
        draft.content_ref(),
        draft.attachments.iter().map(|a| a.id.as_str()),
        mail.is_blank_html(&draft.body_html),
    )
}

pub fn save_draft<M: MailView>(
    mail: &M,
    draft: DraftId,
    save: DraftSave,
    now: Millis,
) -> Result<Effects, AppError<M::Error>> {
    let mut effects = Effects::new();
    match save {
        DraftSave::Create {
            account,
            kind,
            reply_all,
            thread,
            target,
            started_on_latest,
        } => {
            require_account(mail, account)?;
            if mail.draft(&draft)?.is_none() {
                effects.push(Effect::CreateDraft(Box::new(DraftStart {
                    id: draft,
                    account,
                    kind,
                    reply_all,
                    thread,
                    target,
                    started_on_latest,
                    now,
                })));
            }
        }
        DraftSave::Update { fields, rev } => {
            if let Some(rec) = mail.draft(&draft)?
                && !rec.in_outbox
            {
                effects.push(Effect::UpdateDraft {
                    draft: Box::new(rec),
                    fields: Box::new(fields),
                    rev,
                    now,
                });
            }
        }
    }
    Ok(effects)
}

#[must_use]
pub fn after_draft_update(draft: &DraftRecord, untouched: bool) -> Effects {
    if (!untouched || draft.lifecycle.is_kept()) && draft.lifecycle.waits_for.is_none() {
        upsert(draft)
    } else {
        Effects::new()
    }
}

fn upsert(draft: &DraftRecord) -> Effects {
    let mut effects = Effects::new();
    effects.push(Effect::QueueDraftUpsert {
        account: draft.account,
        draft: draft.id.clone(),
        gmail_draft_id: draft.lifecycle.gmail_draft_id.clone(),
    });
    if draft.needs_carried_download() {
        effects.push(Effect::EnsureDraftAttachments {
            account: draft.account,
            draft: draft.id.clone(),
        });
    }
    effects.push(Effect::KickOps(draft.account));
    effects
}

fn discard(draft: DraftRecord, sweep: Sweep) -> Effects {
    let known = draft.lifecycle.gmail_draft_id.is_some();
    let delete_remote = match sweep {
        Sweep::Reset => known || draft.lifecycle.gmail_create_sent,
        Sweep::Launch => known,
    };
    let mut effects = Effects::new();
    effects.push(Effect::DiscardDraft {
        account: draft.account,
        draft: draft.id.clone(),
        gmail_draft_id: draft.lifecycle.gmail_draft_id,
        keep_upserts: sweep == Sweep::Launch,
        delete_remote,
    });
    if delete_remote {
        effects.push(Effect::KickOps(draft.account));
    }
    effects.push(Effect::RemoveDraftFiles(draft.id));
    effects
}

pub fn close_composer<M: MailView>(mail: &M, draft: DraftId) -> Result<Effects, M::Error> {
    let found = mail.draft(&draft)?;
    let mut effects = Effects::new();
    effects.push(Effect::DropComposer(draft));
    let Some(mut rec) = found else {
        return Ok(effects);
    };
    if rec.in_outbox {
        return Ok(effects);
    }
    if is_untouched(mail, &rec) {
        effects.append(discard(rec, Sweep::Reset));
        return Ok(effects);
    }
    let reload = rec.lifecycle.take_gmail_change_skipped();
    rec.lifecycle.keep();
    let reload = match (&rec.lifecycle.gmail_draft_id, reload) {
        (Some(gmail_draft_id), true) => Some(Effect::ReloadDraftFromGmail {
            account: rec.account,
            draft: rec.id.clone(),
            gmail_draft_id: gmail_draft_id.clone(),
        }),
        (Some(_) | None, _) => None,
    };
    effects.push(Effect::PutDraft(Box::new(rec)));
    if let Some(reload) = reload {
        effects.push(reload);
    }
    Ok(effects)
}

pub fn send_draft<M: MailView>(
    mail: &M,
    n: ActionNo,
    draft: DraftId,
    now: Millis,
) -> Result<Effects, AppError<M::Error>> {
    let Some(mut rec) = mail.draft(&draft)? else {
        return Err(AppError::refuse("That draft is gone"));
    };
    if rec.in_outbox {
        return Err(AppError::refuse("That draft is already sending"));
    }
    if let Err(message) = validate_sendable(&rec) {
        return Err(AppError::refuse(message));
    }
    rec.lifecycle.keep();
    rec.lifecycle.gmail_change_skipped = false;
    let account = rec.account;
    Ok(vec![
        Effect::DropComposer(draft),
        Effect::EnqueueSend {
            draft: Box::new(rec),
            send_after: Millis(now.0.saturating_add(SEND_DELAY_MS)),
            undo: UndoEntryId(n.0),
        },
        Effect::KickOutbox(account),
    ]
    .into())
}

pub fn discard_draft<M: MailView>(mail: &M, draft: DraftId) -> Result<Effects, M::Error> {
    let found = mail.draft(&draft)?;
    let mut effects = Effects::new();
    effects.push(Effect::DropComposer(draft));
    if let Some(rec) = found
        && !rec.in_outbox
    {
        effects.append(discard(rec, Sweep::Reset));
    }
    Ok(effects)
}

#[must_use]
pub fn snapshot(item: &OutboxItem) -> OutboxSnapshot {
    OutboxSnapshot {
        state: item.state,
        undo_requested: item.undo_requested,
        toast_closed: item.toast_closed,
        delayed: item.delayed,
        gmail_draft_id: item.gmail_draft_id.clone(),
        sent_message_id: item.sent_message_id.clone(),
    }
}

pub fn apply_snapshot(item: &mut OutboxItem, snap: OutboxSnapshot) {
    item.state = snap.state;
    item.undo_requested = snap.undo_requested;
    item.toast_closed = snap.toast_closed;
    item.delayed = snap.delayed;
    item.gmail_draft_id = snap.gmail_draft_id;
    item.sent_message_id = snap.sent_message_id;
}

fn forget_sent(item: OutboxItem) -> Effects {
    vec![
        Effect::DeleteOutbox(item.id),
        Effect::DeleteDraft(item.draft.clone()),
        Effect::RemoveDraftFiles(item.draft),
    ]
    .into()
}

fn keep_as_draft<M: MailView>(mail: &M, item: &OutboxItem) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    let Some(mut draft) = mail.draft(&item.draft)? else {
        return Ok(effects);
    };
    draft.lifecycle.keep();
    let queued = item.gmail_draft_id.is_none().then(|| upsert(&draft));
    effects.push(Effect::PutDraft(Box::new(draft)));
    if let Some(queued) = queued {
        effects.append(queued);
    }
    Ok(effects)
}

fn trash_sent_labels<M: MailView>(
    mail: &M,
    account: AccountId,
    gmail_msg_id: &GmailMessageId,
) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    if let Some(msg) = mail.message_by_gmail(account, gmail_msg_id)? {
        effects.push(Effect::SetMessageLabels {
            message: msg.id,
            thread: msg.thread,
            labels: msg
                .labels
                .without(&[SystemLabel::Inbox.label_id()])
                .and(&[SystemLabel::Trash.label_id()]),
        });
    }
    Ok(effects)
}

pub fn undo_send<M: MailView>(
    mail: &M,
    account: AccountId,
    outbox: OutboxId,
) -> Result<Effects, AppError<M::Error>> {
    let Some(mut item) = mail.outbox(outbox)? else {
        return Err(AppError::refuse("That change can no longer be undone"));
    };
    let (next, command) = step(snapshot(&item), OutboxEvent::UndoRequested);
    let mut effects = Effects::new();
    match command {
        OutboxCommand::CancelToDraft { .. } => {
            effects.push(Effect::DeleteOutbox(outbox));
            effects.append(keep_as_draft(mail, &item)?);
        }
        OutboxCommand::Persist => {
            if let Some(next) = next {
                apply_snapshot(&mut item, next);
                effects.push(Effect::UpdateOutbox(Box::new(item)));
                effects.push(Effect::KickOutbox(account));
            }
        }
        OutboxCommand::TrashSentAndDelete { message_id } => {
            effects.append(forget_sent(item));
            effects.append(trash_sent_labels(mail, account, &message_id)?);
            effects.push(Effect::QueueTrashMessage {
                account,
                gmail_msg_id: message_id,
            });
            effects.push(Effect::KickOps(account));
            effects.push(Effect::RefreshBadge);
        }
        OutboxCommand::DeleteRowAndUndo => effects.append(forget_sent(item)),
        OutboxCommand::None | OutboxCommand::FetchSentThread { .. } | OutboxCommand::RetrySend => {}
    }
    Ok(effects)
}

pub fn close_toast<M: MailView>(mail: &M, outbox: OutboxId) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    let Some(mut item) = mail.outbox(outbox)? else {
        return Ok(effects);
    };
    let (next, command) = step(snapshot(&item), OutboxEvent::ToastClosed);
    match command {
        OutboxCommand::DeleteRowAndUndo => {
            effects.push(Effect::DeleteUndoForOutbox {
                account: item.account,
                outbox,
            });
            let awaiting_thread_msg = item.thread.is_some()
                && item.sent_message_id.as_ref().is_some_and(|gmail_msg_id| {
                    mail.message_by_gmail(item.account, gmail_msg_id)
                        .ok()
                        .flatten()
                        .is_none()
                });
            if awaiting_thread_msg {
                item.toast_closed = true;
                effects.push(Effect::UpdateOutbox(Box::new(item)));
            } else {
                effects.append(forget_sent(item));
            }
        }
        OutboxCommand::Persist => {
            if let Some(next) = next {
                apply_snapshot(&mut item, next);
                effects.push(Effect::UpdateOutbox(Box::new(item)));
            }
        }
        OutboxCommand::None
        | OutboxCommand::CancelToDraft { .. }
        | OutboxCommand::TrashSentAndDelete { .. }
        | OutboxCommand::FetchSentThread { .. }
        | OutboxCommand::RetrySend => {}
    }
    Ok(effects)
}

pub fn restore_draft_from_outbox<M: MailView>(
    mail: &M,
    outbox: OutboxId,
    notice: Option<&OutboxNotice>,
) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    let Some(item) = mail.outbox(outbox)? else {
        return Ok(effects);
    };
    effects.push(Effect::DeleteUndoForOutbox {
        account: item.account,
        outbox,
    });
    effects.push(Effect::DeleteOutbox(outbox));
    effects.append(keep_as_draft(mail, &item)?);
    if let Some(notice) = notice {
        let (kind, message) = match notice {
            OutboxNotice::Undone => (NoticeKind::SendUndone, String::new()),
            OutboxNotice::Failed(message) => (NoticeKind::SendFailed, message.clone()),
        };
        effects.push(Effect::AddNotice {
            account: item.account,
            kind,
            message,
            draft: Some(item.draft),
            thread: item.thread,
        });
    }
    Ok(effects)
}

pub fn sweep_fresh_drafts<M: MailView>(mail: &M, sweep: Sweep) -> Result<Effects, M::Error> {
    let mut effects = Effects::new();
    for account in mail.account_ids()? {
        for mut draft in mail.drafts_for_account(account)? {
            if draft.in_outbox || draft.lifecycle.is_kept() {
                continue;
            }
            if is_untouched(mail, &draft) {
                effects.append(discard(draft, sweep));
            } else {
                draft.lifecycle.keep();
                effects.push(Effect::PutDraft(Box::new(draft)));
            }
        }
    }
    Ok(effects)
}

pub fn reset<M: MailView>(mail: &M) -> Result<Effects, M::Error> {
    let mut effects = Effects::from(vec![Effect::StageReset, Effect::ResetSubs]);
    effects.append(sweep_fresh_drafts(mail, Sweep::Reset)?);
    Ok(effects)
}

pub fn sweep_after_crash<M: MailView>(mail: &M, now: Millis) -> Result<Effects, M::Error> {
    let mut effects = sweep_fresh_drafts(mail, Sweep::Launch)?;
    for mut item in mail.outbox_all()? {
        if item.state == OutboxState::Sent {
            effects.push(Effect::DeleteUndoForOutbox {
                account: item.account,
                outbox: item.id,
            });
            effects.append(forget_sent(item));
        } else if item.state == OutboxState::Waiting && item.send_after < now && !item.delayed {
            item.delayed = true;
            effects.push(Effect::UpdateOutbox(Box::new(item)));
        }
    }
    Ok(effects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::contract::DraftFields;
    use crate::app::effects::Refusal;
    use crate::app::model::{
        Addr, AttachmentId, DraftDefaults, DraftKind, DraftLifecycle, DraftStage, DraftWait,
        GmailDraftId, MessageId, ThreadId,
    };
    use crate::app::usecases::fake::{ANA, BEN, FakeMail, draft, gmail, labels, message};

    fn id(draft: &str) -> DraftId {
        DraftId(draft.to_owned())
    }

    fn fresh(mut rec: DraftRecord) -> DraftRecord {
        rec.lifecycle = DraftLifecycle::fresh(
            DraftDefaults {
                from: rec.from.clone(),
                to: rec.to.clone(),
                cc: rec.cc.clone(),
                bcc: rec.bcc.clone(),
                subject: rec.subject.clone(),
                body_html: rec.body_html.clone(),
                attachments: Vec::new(),
            },
            None,
        );
        rec
    }

    fn kept(mut rec: DraftRecord) -> DraftRecord {
        rec.lifecycle.stage = DraftStage::Kept;
        rec.lifecycle.gmail_change_skipped = false;
        rec
    }

    fn item(state: OutboxState) -> OutboxItem {
        OutboxItem {
            id: OutboxId(3),
            account: ANA,
            draft: id("d1"),
            thread: Some(ThreadId(5)),
            send_after: Millis(0),
            state,
            gmail_draft_id: None,
            sent_message_id: None,
            undo_requested: false,
            toast_closed: false,
            delayed: false,
            rev: Rev(1),
        }
    }

    fn mail(drafts: Vec<DraftRecord>, outbox: Vec<OutboxItem>) -> FakeMail {
        let mut mail = FakeMail::with_accounts();
        mail.drafts = drafts;
        mail.outbox = outbox;
        mail
    }

    fn refusal<T: std::fmt::Debug>(
        result: Result<T, AppError<std::convert::Infallible>>,
    ) -> String {
        match result {
            Err(AppError::Refusal(Refusal { message, .. })) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn forgotten() -> Vec<Effect> {
        vec![
            Effect::DeleteOutbox(OutboxId(3)),
            Effect::DeleteDraft(id("d1")),
            Effect::RemoveDraftFiles(id("d1")),
        ]
    }

    fn upserted() -> Vec<Effect> {
        vec![
            Effect::QueueDraftUpsert {
                account: ANA,
                draft: id("d1"),
                gmail_draft_id: None,
            },
            Effect::KickOps(ANA),
        ]
    }

    #[test]
    fn sending_keeps_the_draft_queues_it_ten_seconds_out_and_refuses_what_cannot_go() {
        let mut edited = fresh(draft("d1", ANA));
        edited.lifecycle.gmail_change_skipped = true;
        let mut sending = draft("d2", ANA);
        sending.in_outbox = true;
        let mut nobody = draft("d3", ANA);
        nobody.to = Vec::new();
        let mut wrong = draft("d4", ANA);
        wrong.to = vec![Addr::new("nope")];
        let mail = mail(vec![edited.clone(), sending, nobody, wrong], Vec::new());

        assert_eq!(
            send_draft(&mail, ActionNo(5), id("d1"), Millis(1_000))
                .unwrap()
                .as_slice(),
            [
                Effect::DropComposer(id("d1")),
                Effect::EnqueueSend {
                    draft: Box::new(kept(edited)),
                    send_after: Millis(11_000),
                    undo: UndoEntryId(5),
                },
                Effect::KickOutbox(ANA),
            ],
            "the draft is kept, queued ten seconds out and can be undone under the action's number"
        );
        for (draft, message) in [
            ("gone", "That draft is gone"),
            ("d2", "That draft is already sending"),
            ("d3", "Add a recipient"),
            ("d4", "Not sent: nope isn't a valid email address"),
        ] {
            assert_eq!(
                refusal(send_draft(&mail, ActionNo(6), id(draft), Millis(0))),
                message,
                "sending {draft} is refused in these words"
            );
        }
    }

    #[test]
    fn closing_a_composer_discards_an_untouched_draft_and_keeps_an_edited_one() {
        let mut remote = draft("d2", ANA);
        remote.lifecycle.gmail_draft_id = Some(GmailDraftId("gd2".to_owned()));
        remote.lifecycle.gmail_change_skipped = true;
        let mut sending = draft("d3", ANA);
        sending.in_outbox = true;
        let mail = mail(
            vec![fresh(draft("d1", ANA)), remote.clone(), sending],
            Vec::new(),
        );
        let closed = |draft: &str| {
            close_composer(&mail, id(draft))
                .unwrap()
                .as_slice()
                .to_vec()
        };

        assert_eq!(
            closed("d1"),
            [
                Effect::DropComposer(id("d1")),
                Effect::DiscardDraft {
                    account: ANA,
                    draft: id("d1"),
                    gmail_draft_id: None,
                    keep_upserts: false,
                    delete_remote: false,
                },
                Effect::RemoveDraftFiles(id("d1")),
            ],
            "an untouched draft Gmail never saw is discarded locally"
        );
        assert_eq!(
            closed("d2"),
            [
                Effect::DropComposer(id("d2")),
                Effect::PutDraft(Box::new(kept(remote))),
                Effect::ReloadDraftFromGmail {
                    account: ANA,
                    draft: id("d2"),
                    gmail_draft_id: GmailDraftId("gd2".to_owned()),
                },
            ],
            "an edited draft is kept, and a Gmail change skipped while it was open is reloaded"
        );
        for draft in ["d3", "missing"] {
            assert_eq!(
                closed(draft),
                [Effect::DropComposer(id(draft))],
                "a sending or missing draft only loses its composer"
            );
        }
    }

    #[test]
    fn reset_and_launch_discard_fresh_drafts_differently() {
        let mut created = fresh(draft("a", ANA));
        created.lifecycle.gmail_create_sent = true;
        let mut known = fresh(draft("b", ANA));
        known.lifecycle.gmail_draft_id = Some(GmailDraftId("gd-b".to_owned()));
        let mut edited = fresh(draft("c", ANA));
        edited.subject = "Changed".to_owned();
        let mut sending = fresh(draft("e", ANA));
        sending.in_outbox = true;
        let mail = mail(
            vec![
                created,
                known,
                edited.clone(),
                draft("d", ANA),
                sending,
                fresh(draft("f", BEN)),
            ],
            Vec::new(),
        );
        let discard =
            |draft: &str, gmail: Option<&str>, keep_upserts, delete_remote| Effect::DiscardDraft {
                account: if draft == "f" { BEN } else { ANA },
                draft: id(draft),
                gmail_draft_id: gmail.map(|g| GmailDraftId(g.to_owned())),
                keep_upserts,
                delete_remote,
            };

        assert_eq!(
            sweep_fresh_drafts(&mail, Sweep::Reset).unwrap().as_slice(),
            [
                discard("a", None, false, true),
                Effect::KickOps(ANA),
                Effect::RemoveDraftFiles(id("a")),
                discard("b", Some("gd-b"), false, true),
                Effect::KickOps(ANA),
                Effect::RemoveDraftFiles(id("b")),
                Effect::PutDraft(Box::new(kept(edited.clone()))),
                discard("f", None, false, false),
                Effect::RemoveDraftFiles(id("f")),
            ],
            "reset drops queued upserts and deletes on Gmail even when only the create was sent"
        );
        assert_eq!(
            sweep_fresh_drafts(&mail, Sweep::Launch).unwrap().as_slice(),
            [
                discard("a", None, true, false),
                Effect::RemoveDraftFiles(id("a")),
                discard("b", Some("gd-b"), true, true),
                Effect::KickOps(ANA),
                Effect::RemoveDraftFiles(id("b")),
                Effect::PutDraft(Box::new(kept(edited))),
                discard("f", None, true, false),
                Effect::RemoveDraftFiles(id("f")),
            ],
            "launch keeps queued upserts and deletes on Gmail only when the draft id is known"
        );
    }

    #[test]
    fn reset_drops_every_subscription_before_it_sweeps() {
        assert_eq!(
            reset(&mail(Vec::new(), Vec::new())).unwrap().as_slice(),
            [Effect::StageReset, Effect::ResetSubs],
            "with no drafts a reset only drops the subscriptions"
        );
    }

    #[test]
    fn undoing_a_send_depends_on_how_far_it_got() {
        let waiting = mail(vec![draft("d1", ANA)], vec![item(OutboxState::Waiting)]);
        let mut expected = vec![
            Effect::DeleteOutbox(OutboxId(3)),
            Effect::PutDraft(Box::new(draft("d1", ANA))),
        ];
        expected.extend(upserted());
        assert_eq!(
            undo_send(&waiting, ANA, OutboxId(3)).unwrap().as_slice(),
            expected,
            "a waiting send goes back to a draft that is saved to Gmail again"
        );

        let mut written = item(OutboxState::Waiting);
        written.gmail_draft_id = Some(GmailDraftId("gd1".to_owned()));
        assert_eq!(
            undo_send(
                &mail(vec![draft("d1", ANA)], vec![written]),
                ANA,
                OutboxId(3)
            )
            .unwrap()
            .as_slice(),
            [
                Effect::DeleteOutbox(OutboxId(3)),
                Effect::PutDraft(Box::new(draft("d1", ANA))),
            ],
            "a send whose Gmail draft is already written needs no new save"
        );

        let mut asked = item(OutboxState::Sending);
        asked.undo_requested = true;
        assert_eq!(
            undo_send(
                &mail(Vec::new(), vec![item(OutboxState::Sending)]),
                ANA,
                OutboxId(3)
            )
            .unwrap()
            .as_slice(),
            [
                Effect::UpdateOutbox(Box::new(asked.clone())),
                Effect::KickOutbox(ANA)
            ],
            "a send in flight is marked for undo"
        );
        assert!(
            undo_send(&mail(Vec::new(), vec![asked]), ANA, OutboxId(3))
                .unwrap()
                .as_slice()
                .is_empty(),
            "asking twice changes nothing"
        );
        assert_eq!(
            refusal(undo_send(&mail(Vec::new(), Vec::new()), ANA, OutboxId(3))),
            "That change can no longer be undone",
            "a send that is gone cannot be undone"
        );
    }

    #[test]
    fn undoing_a_sent_message_trashes_it_here_when_known_and_always_on_gmail() {
        let mut sent = item(OutboxState::Sent);
        sent.sent_message_id = Some(gmail(7));
        let known = mail(Vec::new(), vec![sent.clone()]).thread(
            ANA,
            5,
            None,
            vec![message(7, &["INBOX", "SENT"])],
        );
        let on_gmail = vec![
            Effect::QueueTrashMessage {
                account: ANA,
                gmail_msg_id: gmail(7),
            },
            Effect::KickOps(ANA),
            Effect::RefreshBadge,
        ];

        let mut expected = forgotten();
        expected.push(Effect::SetMessageLabels {
            message: MessageId(7),
            thread: ThreadId(5),
            labels: labels(&["SENT", "TRASH"]),
        });
        expected.extend(on_gmail.clone());
        assert_eq!(
            undo_send(&known, ANA, OutboxId(3)).unwrap().as_slice(),
            expected,
            "a sent message already here moves from the inbox to the trash and is trashed on Gmail"
        );

        let mut expected = forgotten();
        expected.extend(on_gmail);
        assert_eq!(
            undo_send(&mail(Vec::new(), vec![sent]), ANA, OutboxId(3))
                .unwrap()
                .as_slice(),
            expected,
            "a sent message not here yet is still trashed on Gmail"
        );
        assert_eq!(
            undo_send(
                &mail(Vec::new(), vec![item(OutboxState::Sent)]),
                ANA,
                OutboxId(3)
            )
            .unwrap()
            .as_slice(),
            forgotten(),
            "a send confirmed without a message id is only forgotten"
        );
    }

    #[test]
    fn closing_the_toast_forgets_a_sent_message_only_once_it_has_arrived() {
        let mut sent = item(OutboxState::Sent);
        sent.sent_message_id = Some(gmail(7));
        let forget_undo = Effect::DeleteUndoForOutbox {
            account: ANA,
            outbox: OutboxId(3),
        };
        let mut closed = sent.clone();
        closed.toast_closed = true;
        assert_eq!(
            close_toast(&mail(Vec::new(), vec![sent.clone()]), OutboxId(3))
                .unwrap()
                .as_slice(),
            [forget_undo.clone(), Effect::UpdateOutbox(Box::new(closed)),],
            "a reply not yet in its conversation keeps its row, with the toast closed"
        );

        let arrived =
            mail(Vec::new(), vec![sent.clone()]).thread(ANA, 5, None, vec![message(7, &["SENT"])]);
        let mut expected = vec![forget_undo];
        expected.extend(forgotten());
        assert_eq!(
            close_toast(&arrived, OutboxId(3)).unwrap().as_slice(),
            expected,
            "once the message is here the send is forgotten"
        );

        sent.thread = None;
        assert_eq!(
            close_toast(&mail(Vec::new(), vec![sent]), OutboxId(3))
                .unwrap()
                .as_slice(),
            expected,
            "a new message has no conversation to wait for"
        );

        let mut waiting_closed = item(OutboxState::Waiting);
        waiting_closed.toast_closed = true;
        assert_eq!(
            close_toast(
                &mail(Vec::new(), vec![item(OutboxState::Waiting)]),
                OutboxId(3)
            )
            .unwrap()
            .as_slice(),
            [Effect::UpdateOutbox(Box::new(waiting_closed.clone()))],
            "a send still waiting only records that its toast was closed"
        );
        for outbox in [vec![waiting_closed], Vec::new()] {
            assert!(
                close_toast(&mail(Vec::new(), outbox), OutboxId(3))
                    .unwrap()
                    .as_slice()
                    .is_empty(),
                "a toast already closed or a missing send changes nothing"
            );
        }
    }

    #[test]
    fn a_send_the_worker_gives_back_becomes_a_draft_again_with_its_notice() {
        let restored = |notice: Option<&OutboxNotice>| {
            restore_draft_from_outbox(
                &mail(vec![draft("d1", ANA)], vec![item(OutboxState::Waiting)]),
                OutboxId(3),
                notice,
            )
            .unwrap()
            .as_slice()
            .to_vec()
        };
        let mut base = vec![
            Effect::DeleteUndoForOutbox {
                account: ANA,
                outbox: OutboxId(3),
            },
            Effect::DeleteOutbox(OutboxId(3)),
            Effect::PutDraft(Box::new(draft("d1", ANA))),
        ];
        base.extend(upserted());
        let notice = |kind, message: &str| Effect::AddNotice {
            account: ANA,
            kind,
            message: message.to_owned(),
            draft: Some(id("d1")),
            thread: Some(ThreadId(5)),
        };

        assert_eq!(
            restored(None),
            base,
            "without a notice the draft just returns"
        );
        let mut failed = base.clone();
        failed.push(notice(NoticeKind::SendFailed, "Rejected by Gmail"));
        assert_eq!(
            restored(Some(&OutboxNotice::Failed("Rejected by Gmail".to_owned()))),
            failed,
            "a failed send says why"
        );
        let mut undone = base;
        undone.push(notice(NoticeKind::SendUndone, ""));
        assert_eq!(
            restored(Some(&OutboxNotice::Undone)),
            undone,
            "an undone send says so without a message"
        );
        assert!(
            restore_draft_from_outbox(&mail(Vec::new(), Vec::new()), OutboxId(3), None)
                .unwrap()
                .as_slice()
                .is_empty(),
            "a send that is gone restores nothing"
        );
    }

    #[test]
    fn an_edit_is_saved_to_gmail_once_the_draft_is_touched_and_complete() {
        let touched = draft("d1", ANA);
        assert_eq!(
            after_draft_update(&touched, false).as_slice(),
            upserted(),
            "an edited draft is queued for Gmail"
        );
        assert_eq!(
            after_draft_update(&touched, true).as_slice(),
            upserted(),
            "a kept draft is queued even when it reads as untouched"
        );
        assert!(
            after_draft_update(&fresh(draft("d1", ANA)), true)
                .as_slice()
                .is_empty(),
            "an untouched fresh draft is not sent to Gmail"
        );
        let mut waiting = draft("d1", ANA);
        waiting.lifecycle.waits_for = Some(DraftWait::TargetBody);
        assert!(
            after_draft_update(&waiting, false).as_slice().is_empty(),
            "a draft still waiting for its quoted message is not sent yet"
        );
        let mut carrying = draft("d1", ANA);
        carrying.attachments = vec![DraftAttachmentItem {
            id: "a1".to_owned(),
            filename: "a.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            size: 3,
            path: None,
            source: Some(AttachmentId(9)),
            gmail_att_id: None,
            added: None,
        }];
        assert_eq!(
            after_draft_update(&carrying, false).as_slice(),
            [
                upserted()[0].clone(),
                Effect::EnsureDraftAttachments {
                    account: ANA,
                    draft: id("d1"),
                },
                Effect::KickOps(ANA),
            ],
            "a carried file not yet downloaded is fetched before the upload"
        );
    }

    #[test]
    fn launch_forgets_sent_rows_and_marks_overdue_waiting_sends_delayed() {
        let row = |outbox: i64, state, send_after: i64, delayed| {
            let mut row = item(state);
            row.id = OutboxId(outbox);
            row.draft = id(&format!("o{outbox}"));
            row.send_after = Millis(send_after);
            row.delayed = delayed;
            row
        };
        let mail = mail(
            Vec::new(),
            vec![
                row(1, OutboxState::Sent, 0, false),
                row(2, OutboxState::Waiting, 50, false),
                row(3, OutboxState::Waiting, 200, false),
                row(4, OutboxState::Waiting, 50, true),
                row(5, OutboxState::Sending, 50, false),
            ],
        );
        assert_eq!(
            sweep_after_crash(&mail, Millis(100)).unwrap().as_slice(),
            [
                Effect::DeleteUndoForOutbox {
                    account: ANA,
                    outbox: OutboxId(1),
                },
                Effect::DeleteOutbox(OutboxId(1)),
                Effect::DeleteDraft(id("o1")),
                Effect::RemoveDraftFiles(id("o1")),
                Effect::UpdateOutbox(Box::new(row(2, OutboxState::Waiting, 50, true))),
            ],
            "a sent row is forgotten; only the overdue, not yet delayed waiting send is marked delayed"
        );
    }

    #[test]
    fn a_draft_is_started_only_under_a_new_id_for_a_known_account() {
        let mut sending = draft("d2", ANA);
        sending.in_outbox = true;
        let mail = mail(vec![draft("d1", ANA), sending], Vec::new());
        let create = |draft: &str, account| {
            save_draft(
                &mail,
                id(draft),
                DraftSave::Create {
                    account,
                    kind: DraftKind::Reply,
                    reply_all: true,
                    thread: Some(ThreadId(5)),
                    target: Some(MessageId(7)),
                    started_on_latest: true,
                },
                Millis(40),
            )
        };
        assert_eq!(
            create("d9", ANA).unwrap().as_slice(),
            [Effect::CreateDraft(Box::new(DraftStart {
                id: id("d9"),
                account: ANA,
                kind: DraftKind::Reply,
                reply_all: true,
                thread: Some(ThreadId(5)),
                target: Some(MessageId(7)),
                started_on_latest: true,
                now: Millis(40),
            }))],
            "a new id starts a draft"
        );
        assert!(
            create("d1", ANA).unwrap().as_slice().is_empty(),
            "an id that already exists is left alone"
        );
        assert_eq!(
            refusal(create("d9", AccountId(9))),
            "That account is no longer in Supermonkey",
            "an unknown account is refused"
        );
    }

    #[test]
    fn an_edit_reaches_only_a_stored_draft_that_is_not_sending() {
        let mut sending = draft("d2", ANA);
        sending.in_outbox = true;
        let mail = mail(vec![draft("d1", ANA), sending], Vec::new());
        let fields = DraftFields {
            from: None,
            to: vec![Addr::new("lee@oak.test")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Changed".to_owned(),
            body_html: "<p>New</p>".to_owned(),
            attachments: Vec::new(),
        };
        let update = |draft: &str| {
            save_draft(
                &mail,
                id(draft),
                DraftSave::Update {
                    fields: fields.clone(),
                    rev: Rev(4),
                },
                Millis(40),
            )
            .unwrap()
            .as_slice()
            .to_vec()
        };
        assert_eq!(
            update("d1"),
            [Effect::UpdateDraft {
                draft: Box::new(draft("d1", ANA)),
                fields: Box::new(fields.clone()),
                rev: Rev(4),
                now: Millis(40),
            }],
            "an edit is applied to the stored draft"
        );
        for draft in ["d2", "missing"] {
            assert!(
                update(draft).is_empty(),
                "an edit to a sending or missing draft is dropped"
            );
        }
    }

    #[test]
    fn merge_attachments_preserves_server_added_after_client_rev() {
        let existing = vec![
            DraftAttachmentItem {
                id: "a1".to_owned(),
                filename: "old.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size: 10,
                path: Some("/tmp/old.txt".to_owned()),
                source: None,
                gmail_att_id: None,
                added: Some(Rev(2)),
            },
            DraftAttachmentItem {
                id: "a2".to_owned(),
                filename: "late.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                size: 20,
                path: None,
                source: Some(AttachmentId(5)),
                gmail_att_id: None,
                added: Some(Rev(6)),
            },
        ];
        let incoming = vec![DraftAttachment {
            id: "a3".to_owned(),
            filename: "user.png".to_owned(),
            mime_type: "image/png".to_owned(),
            size: 30,
            path: Some("/tmp/user.png".to_owned()),
            source: None,
        }];
        let merged = merge_attachments(existing, incoming, Rev(4));
        let ids: Vec<&str> = merged.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["a3", "a2"]);
    }

    #[test]
    fn validate_sendable_reports_exact_recipient_messages() {
        let mut draft = DraftRecord {
            id: DraftId("d1".to_owned()),
            account: AccountId(1),
            kind: DraftKind::New,
            reply_all: false,
            thread: None,
            target: None,
            started_on_latest: false,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            body_html: String::new(),
            snippet: String::new(),
            quote_html: None,
            attachments: Vec::new(),
            in_reply_to: None,
            references: Vec::new(),
            updated_at: Millis(0),
            lifecycle: DraftLifecycle::kept(),
            rev: Rev(1),
            in_outbox: false,
        };
        assert_eq!(validate_sendable(&draft).unwrap_err(), "Add a recipient");
        draft.to = vec![Addr::new("not-an-email")];
        assert_eq!(
            validate_sendable(&draft).unwrap_err(),
            "Not sent: not-an-email isn't a valid email address"
        );
        draft.cc = vec![Addr::new("also-bad")];
        assert_eq!(
            validate_sendable(&draft).unwrap_err(),
            "Fix these addresses: not-an-email, also-bad"
        );
    }
}
