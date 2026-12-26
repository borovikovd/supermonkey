use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::db::{
    AccountRecord, ContactSighting, MessageBodyWrite, MessageRecord, NewAttachment, NewMessage,
    Priority as StorePriority, ReadPool, StoreError, WriteTx,
};
use crate::gmail::{
    Format, Gmail, GmailError, Message as WireMessage, Outcome, Priority as GmailPriority,
};
use crate::mime::{CidImages, Part, parse_message, snippet_text};
use crate::model::{
    AccountId, Addr, GmailMessageId, GmailThreadId, HistoryId, Identity, LabelId, LabelSet,
    MessageId, Millis, OpKind, Rev, SystemLabel, Thread, ThreadId, gmail_draft_aim,
    is_forward_subject,
};

use super::super::attachments::apply_quarantine;
use super::super::draft_actions::schedule_draft_upsert;
use super::super::drafts::complete_waiting_drafts_for_message;
use super::super::events::{Effect, NewMailAlert};
use super::super::files::sanitize_filename;
use super::super::ops_payload::{ModifyOpPayload, TrashSentOpPayload};
use super::super::outbox::cleanup_landed_outbox;
use super::super::writer_state::WriterState;
use super::worker::AccountSlot;

#[derive(Debug, Default)]
pub(crate) struct IngestResult {
    pub(crate) thread_id: Option<ThreadId>,
    pub(crate) unknown_labels: bool,
    pub(crate) added_messages: bool,
    pub(crate) alerts: Vec<NewMailAlert>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IngestOpts {
    pub(crate) format: Format,
    pub(crate) priority: GmailPriority,
    pub(crate) notify_new_mail: bool,
    pub(crate) save_attachments: bool,
}

struct PreparedMessage {
    new_msg: NewMessage,
    body: Option<PreparedBody>,
    sent_by_me: bool,
}

struct PreparedBody {
    html: String,
    quote_html: Option<String>,
    body_text: String,
    attachments: Vec<NewAttachment>,
}

#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "Db carries a lifetime so a closure is needed for ReadPool::read HRTB"
)]
pub(super) async fn current_rev(pool: &Arc<ReadPool>) -> Rev {
    pool.read(|db| db.rev()).await.unwrap_or(Rev(0))
}

pub(super) async fn resolve_cid_images(
    gmail: &Gmail,
    msg_id: &GmailMessageId,
    parts: &mut [Part],
    priority: GmailPriority,
    strict_errors: bool,
) -> Result<CidImages, GmailError> {
    let mut cids = CidImages::new();
    for p in parts {
        if !p.is_inline {
            continue;
        }
        let Some(cid) = p.content_id.as_deref() else {
            continue;
        };
        if let Some(bytes) = p.inline_data.take() {
            cids.insert(cid, p.mime_type.clone(), bytes);
        } else if let Some(att_id) = &p.attachment_id {
            match gmail.get_attachment(msg_id, att_id, priority).await {
                Ok(bytes) => cids.insert(cid, p.mime_type.clone(), bytes),
                Err(err) if strict_errors && (err.is_transient() || err.is_auth_failed()) => {
                    return Err(err);
                }
                Err(_) => {}
            }
        }
    }
    Ok(cids)
}

pub(super) fn sighting_from_wire(msg: WireMessage) -> Option<ContactSighting> {
    let payload = msg.payload?;
    let parsed = parse_message(payload);
    let labels: LabelSet = msg.label_ids.into_iter().collect();
    if labels.has(SystemLabel::Draft) {
        return None;
    }
    let from = parsed
        .headers
        .from
        .into_iter()
        .next()
        .unwrap_or_else(|| Addr::new(""));
    Some(ContactSighting {
        gmail_msg_id: msg.id,
        date: msg
            .internal_date
            .or(parsed.headers.date)
            .unwrap_or(Millis(0)),
        sent_by_me: labels.has(SystemLabel::Sent),
        is_list: parsed.headers.is_list,
        from,
        to: parsed.headers.to,
        cc: parsed.headers.cc,
    })
}

pub(crate) async fn fetch_and_ingest_thread(
    slot: &AccountSlot,
    gmail: &Gmail,
    gmail_tid: &GmailThreadId,
    opts: IngestOpts,
) -> Result<IngestResult, GmailError> {
    let start_rev = current_rev(&slot.env.pool).await;
    let wire = match gmail
        .get_thread(gmail_tid, opts.format, opts.priority)
        .await
    {
        Ok(t) => t,
        Err(err) if err.outcome == Outcome::NotFound => {
            delete_missing_thread(slot, gmail_tid.clone()).await;
            return Ok(IngestResult::default());
        }
        Err(err) => return Err(err),
    };

    let wire_history = wire.history_id;
    let gid = wire.id;
    let acct = slot.account;
    let identity = slot
        .env
        .pool
        .read(move |db| Ok::<_, StoreError>(db.account(acct)?.map(AccountRecord::into_identity)))
        .await
        .ok()
        .flatten();
    let att_dir = opts
        .save_attachments
        .then(|| slot.env.files.attachments_dir());
    let prepared = prepare_wire_thread(
        wire.messages,
        identity.as_ref(),
        gmail,
        slot,
        att_dir.as_deref(),
        opts,
    )
    .await?;

    let acct = slot.account;
    let outcome = slot
        .env
        .writer
        .call(StorePriority::Sync, move |tx, state| {
            commit_ingested_thread(
                tx,
                state,
                CommitArgs {
                    account: acct,
                    gmail_tid: &gid,
                    wire_history,
                    start_rev,
                    full_fetch: opts.format == Format::Full,
                    notify_new_mail: opts.notify_new_mail,
                },
                prepared,
            )
        })
        .await;

    Ok(outcome.unwrap_or_else(|err| {
        tracing::warn!(error = %err, "failed to commit ingested thread");
        IngestResult::default()
    }))
}

async fn delete_missing_thread(slot: &AccountSlot, gid: GmailThreadId) {
    let acct = slot.account;
    slot.write_sync("delete 404 thread", move |tx, state| {
        if let Some(tid) = tx.read().thread_by_gmail(acct, &gid)? {
            tx.delete_thread(tid)?;
            state.emit(Effect::RefreshBadge);
        }
        Ok(())
    })
    .await;
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "parses MIME headers, inline CID images, sanitized HTML body, and attachments per message"
)]
async fn prepare_wire_thread(
    messages: Vec<WireMessage>,
    identity: Option<&Identity>,
    gmail: &Gmail,
    slot: &AccountSlot,
    attachments_dir: Option<&Path>,
    opts: IngestOpts,
) -> Result<Vec<PreparedMessage>, GmailError> {
    let mut out = Vec::with_capacity(messages.len());
    for msg in messages {
        let Some(payload) = msg.payload else {
            continue;
        };
        let mut parsed = parse_message(payload);
        let date = msg
            .internal_date
            .or(parsed.headers.date)
            .unwrap_or(Millis(0));
        let labels: LabelSet = msg.label_ids.into_iter().collect();
        let is_draft = labels.has(SystemLabel::Draft);
        let has_attachments =
            (opts.format == Format::Full).then(|| parsed.parts.iter().any(|p| !p.is_inline));

        let body = if opts.format == Format::Full && !is_draft {
            let cids =
                resolve_cid_images(gmail, &msg.id, &mut parsed.parts, opts.priority, true).await?;
            let rendered = parsed
                .raw_body
                .render(&cids, is_forward_subject(&parsed.headers.subject));
            let now = slot.env.clock.now();
            let mut attachments = Vec::with_capacity(parsed.parts.len());
            for p in parsed.parts {
                let local_path = if !p.is_inline
                    && p.attachment_id.is_none()
                    && let Some(bytes) = p.inline_data
                    && let Some(dir) = attachments_dir
                {
                    let path = inline_attachment_path(dir, &msg.id, &p.id, &p.filename);
                    save_inline_attachment(path, bytes, now).await
                } else {
                    None
                };
                attachments.push(NewAttachment {
                    part_id: p.id,
                    filename: p.filename,
                    mime_type: p.mime_type,
                    size: p.size,
                    gmail_att_id: p.attachment_id,
                    content_id: p.content_id,
                    is_inline: p.is_inline,
                    local_path,
                });
            }
            Some(PreparedBody {
                html: rendered.html,
                quote_html: rendered.quote_html,
                body_text: rendered.text,
                attachments,
            })
        } else {
            None
        };

        let snippet = if msg.snippet.is_empty() {
            body.as_ref().map_or_default(|b| snippet_text(&b.html))
        } else {
            match html_escape::decode_html_entities(&msg.snippet) {
                std::borrow::Cow::Borrowed(_) => msg.snippet,
                std::borrow::Cow::Owned(decoded) => decoded,
            }
        };

        let from = parsed
            .headers
            .from
            .into_iter()
            .next()
            .unwrap_or_else(|| Addr::new(""));
        let sent_by_me =
            labels.has(SystemLabel::Sent) || identity.is_some_and(|id| id.is_mine(&from.email));

        out.push(PreparedMessage {
            new_msg: NewMessage {
                gmail_id: msg.id,
                date,
                from,
                to: parsed.headers.to,
                cc: parsed.headers.cc,
                bcc: parsed.headers.bcc,
                reply_to: parsed.headers.reply_to,
                subject: parsed.headers.subject,
                snippet,
                message_id_hdr: parsed.headers.message_id,
                in_reply_to: parsed.headers.in_reply_to,
                references: parsed.headers.references,
                is_list: parsed.headers.is_list,
                is_draft,
                sm_draft_id: parsed.headers.draft_id,
                labels,
                has_attachments,
            },
            body,
            sent_by_me,
        });
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct CommitArgs<'a> {
    account: AccountId,
    gmail_tid: &'a GmailThreadId,
    wire_history: Option<HistoryId>,
    start_rev: Rev,
    full_fetch: bool,
    notify_new_mail: bool,
}

struct PriorThread {
    identity: Identity,
    tid: Option<ThreadId>,
    row: Option<crate::db::ThreadRow>,
    thread: Option<Thread>,
    messages: Vec<MessageRecord>,
}

impl PriorThread {
    fn load(
        tx: &WriteTx<'_>,
        account: AccountId,
        gmail_tid: &GmailThreadId,
    ) -> Result<Option<Self>, StoreError> {
        let Some(acct) = tx.read().account(account)? else {
            return Ok(None);
        };
        let tid = tx.read().thread_by_gmail(account, gmail_tid)?;
        let row = tid
            .map(|id| tx.read().thread_row(id))
            .transpose()?
            .flatten();
        let thread = tid.map(|id| tx.read().thread_facts(id)).transpose()?;
        let messages = tid
            .map(|id| tx.read().thread_messages(id))
            .transpose()?
            .unwrap_or_default();
        Ok(Some(Self {
            identity: acct.into_identity(),
            tid,
            row,
            thread,
            messages,
        }))
    }

    fn is_outdated(&self, incoming: Option<HistoryId>) -> bool {
        self.row
            .as_ref()
            .and_then(|r| r.history_id)
            .zip(incoming)
            .is_some_and(|(cur, wire)| wire < cur)
    }
}

struct SyncedMessages {
    tid: ThreadId,
    added_messages: bool,
    sightings: Vec<ContactSighting>,
    stored_body_ids: Vec<MessageId>,
}

fn commit_ingested_thread(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    args: CommitArgs<'_>,
    mut prepared: Vec<PreparedMessage>,
) -> Result<IngestResult, StoreError> {
    let account = args.account;
    let Some(prior) = PriorThread::load(tx, account, args.gmail_tid)? else {
        return Ok(IngestResult::default());
    };

    if prior.is_outdated(args.wire_history) {
        // An outdated response must not regress metadata/labels, but a Full fetch
        // can still safely backfill missing bodies on already-known messages.
        if args.full_fetch && prior.tid.is_some() {
            store_missing_bodies(tx, state, &prior.messages, &prepared)?;
        }
        return Ok(IngestResult {
            thread_id: prior.tid,
            ..IngestResult::default()
        });
    }

    let unknown_labels = remap_and_check_labels(tx, account, &mut prepared)?;
    reapply_local_ops(tx, state, account, args.start_rev, &mut prepared)?;

    if prepared.iter().all(|p| p.new_msg.is_draft) {
        if let Some(tid) = prior.tid {
            tx.delete_thread(tid)?;
            state.emit(Effect::RefreshBadge);
        }
        return Ok(IngestResult {
            unknown_labels,
            ..IngestResult::default()
        });
    }

    let tid = tx.place_thread(account, args.gmail_tid, args.wire_history)?;
    let synced = sync_thread_messages(tx, account, tid, &prior.messages, prepared)?;
    tx.derive_thread(tid)?;
    if let Some(h) = args.wire_history {
        tx.set_thread_history_id(tid, h)?;
    }

    let alerts = reconcile_post_commit(tx, state, &args, &prior, &synced)?;
    state.emit(Effect::RefreshBadge);
    Ok(IngestResult {
        thread_id: Some(tid),
        unknown_labels,
        added_messages: synced.added_messages,
        alerts,
    })
}

fn reconcile_post_commit(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    args: &CommitArgs<'_>,
    prior: &PriorThread,
    synced: &SyncedMessages,
) -> Result<Vec<NewMailAlert>, StoreError> {
    let tid = synced.tid;
    cleanup_landed_outbox(tx, state, tid, |gmid| {
        synced.sightings.iter().any(|s| s.gmail_msg_id == *gmid)
    })?;
    complete_waiting_drafts(tx, state, &synced.stored_body_ids)?;

    let after_row = tx.read().thread_row(tid)?;
    let after_thread = tx.read().thread_facts(tid)?;

    if prior.row.as_ref().and_then(|r| r.snooze_until).is_some()
        && after_row.as_ref().is_some_and(|r| r.in_inbox)
        && Thread::gained_inbox(prior.thread.as_ref(), &after_thread, &prior.identity)
    {
        tx.set_thread_snooze(tid, None)?;
        state.emit(Effect::KickSnooze);
    }

    if !synced.sightings.is_empty() {
        tx.record_contacts(args.account, &synced.sightings)?;
    }
    relink_unlinked_drafts_to_thread(tx, args.account, tid, args.gmail_tid, &after_thread)?;

    if args.notify_new_mail {
        collect_new_mail_alerts(
            tx,
            tid,
            args.gmail_tid,
            prior.thread.as_ref(),
            &after_thread,
        )
    } else {
        Ok(Vec::new())
    }
}

fn remap_and_check_labels(
    tx: &WriteTx<'_>,
    account: AccountId,
    prepared: &mut [PreparedMessage],
) -> Result<bool, StoreError> {
    let (remapped, known_locals) = load_label_maps(tx, account)?;
    let mut unknown_labels = false;
    for item in prepared {
        let needs_remap = !remapped.is_empty()
            && item
                .new_msg
                .labels
                .iter()
                .any(|gid| remapped.contains_key(gid));
        if needs_remap {
            let mut mapped = LabelSet::new();
            for gid in std::mem::take(&mut item.new_msg.labels) {
                if let Some(local) = remapped.get(&gid) {
                    mapped.insert(local.clone());
                } else {
                    if !SystemLabel::is_system_id(gid.as_str()) && !known_locals.contains(&gid) {
                        unknown_labels = true;
                    }
                    mapped.insert(gid);
                }
            }
            item.new_msg.labels = mapped;
        } else if !unknown_labels {
            unknown_labels =
                item.new_msg.labels.iter().any(|gid| {
                    !SystemLabel::is_system_id(gid.as_str()) && !known_locals.contains(gid)
                });
        }
    }
    Ok(unknown_labels)
}

fn sync_thread_messages(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    tid: ThreadId,
    prior_msgs: &[MessageRecord],
    prepared: Vec<PreparedMessage>,
) -> Result<SyncedMessages, StoreError> {
    let prior_gids: HashSet<&GmailMessageId> = prior_msgs.iter().map(|m| &m.gmail_id).collect();
    let added_messages = prepared
        .iter()
        .any(|p| !p.new_msg.is_draft && !prior_gids.contains(&p.new_msg.gmail_id));
    if !prior_msgs.is_empty() {
        let incoming_gids: HashSet<&GmailMessageId> =
            prepared.iter().map(|p| &p.new_msg.gmail_id).collect();
        for old in prior_msgs {
            if !incoming_gids.contains(&old.gmail_id) {
                tx.delete_message(old.id)?;
            }
        }
    }

    let mut sightings = Vec::new();
    let mut stored_body_ids = Vec::new();
    for item in prepared {
        if item.new_msg.is_draft {
            continue;
        }
        let msg_id = tx.upsert_message(account, tid, &item.new_msg)?;
        if let Some(body) = &item.body {
            tx.store_message_body(
                msg_id,
                &MessageBodyWrite {
                    html: &body.html,
                    quote_html: body.quote_html.as_deref(),
                    body_text: &body.body_text,
                    attachments: &body.attachments,
                },
            )?;
            stored_body_ids.push(msg_id);
        }
        sightings.push(ContactSighting {
            gmail_msg_id: item.new_msg.gmail_id,
            date: item.new_msg.date,
            sent_by_me: item.sent_by_me,
            is_list: item.new_msg.is_list,
            from: item.new_msg.from,
            to: item.new_msg.to,
            cc: item.new_msg.cc,
        });
    }

    Ok(SyncedMessages {
        tid,
        added_messages,
        sightings,
        stored_body_ids,
    })
}

fn complete_waiting_drafts(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    msg_ids: &[MessageId],
) -> Result<(), StoreError> {
    for &msg_id in msg_ids {
        for draft in complete_waiting_drafts_for_message(tx, msg_id)? {
            if draft.in_outbox {
                state.emit(Effect::KickOutbox(draft.account));
            } else {
                schedule_draft_upsert(tx, state, draft)?;
            }
        }
    }
    Ok(())
}

fn collect_new_mail_alerts(
    tx: &WriteTx<'_>,
    tid: ThreadId,
    gmail_tid: &GmailThreadId,
    before_thread: Option<&Thread>,
    after_thread: &Thread,
) -> Result<Vec<NewMailAlert>, StoreError> {
    let old_ids: HashSet<&GmailMessageId> =
        before_thread.map_or_default(|t| t.messages().iter().map(|m| &m.gmail_id).collect());
    let mut all_identities: Option<Vec<Identity>> = None;
    let mut alerts = Vec::new();
    for msg in after_thread.messages() {
        if !msg.is_live()
            || !msg.has(SystemLabel::Inbox)
            || !msg.has(SystemLabel::Unread)
            || old_ids.contains(&msg.gmail_id)
        {
            continue;
        }
        let identities = match all_identities.as_deref() {
            Some(ids) => ids,
            None => all_identities.insert(
                tx.read()
                    .accounts()?
                    .into_iter()
                    .map(AccountRecord::into_identity)
                    .collect(),
            ),
        };
        if identities.iter().any(|id| id.is_mine(&msg.from.email)) {
            continue;
        }
        alerts.push(NewMailAlert {
            thread_id: tid,
            gmail_thread_id: gmail_tid.clone(),
            sender: msg.sender_display().to_owned(),
            subject: msg.subject.clone(),
            snippet: msg.snippet.clone(),
        });
    }
    Ok(alerts)
}

fn store_missing_bodies(
    tx: &mut WriteTx<'_>,
    state: &mut WriterState,
    existing: &[MessageRecord],
    prepared: &[PreparedMessage],
) -> Result<(), StoreError> {
    let by_gid: HashMap<&GmailMessageId, &MessageRecord> =
        existing.iter().map(|m| (&m.gmail_id, m)).collect();
    let mut stored_body_ids = Vec::new();
    for item in prepared {
        if let Some(body) = &item.body
            && let Some(rec) = by_gid.get(&item.new_msg.gmail_id)
            && !rec.has_body
        {
            tx.store_message_body(
                rec.id,
                &MessageBodyWrite {
                    html: &body.html,
                    quote_html: body.quote_html.as_deref(),
                    body_text: &body.body_text,
                    attachments: &body.attachments,
                },
            )?;
            stored_body_ids.push(rec.id);
        }
    }
    complete_waiting_drafts(tx, state, &stored_body_ids)
}

fn inline_attachment_path(
    dir: &Path,
    msg_id: &GmailMessageId,
    part_id: &str,
    filename: &str,
) -> std::path::PathBuf {
    let clean_msg = sanitize_filename(&msg_id.0);
    let clean_part = sanitize_filename(part_id);
    let clean_name = sanitize_filename(filename);
    dir.join(format!("inline-{clean_msg}-{clean_part}-{clean_name}"))
}

async fn save_inline_attachment(
    path: std::path::PathBuf,
    bytes: Vec<u8>,
    now: Millis,
) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return None;
        }
        if std::fs::write(&path, &bytes).is_err() {
            return None;
        }
        if let Err(err) = apply_quarantine(&path, now) {
            tracing::warn!(error = %err, "quarantine inline attachment failed; removing file");
            let _removed = std::fs::remove_file(&path).is_ok();
            return None;
        }
        Some(path.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

fn load_label_maps(
    tx: &WriteTx<'_>,
    account: AccountId,
) -> Result<(HashMap<LabelId, LabelId>, HashSet<LabelId>), StoreError> {
    let labels = tx.read().labels(account)?;
    let mut remapped = HashMap::new();
    let mut known_locals = HashSet::with_capacity(labels.len());
    for l in labels {
        if let Some(gid) = l.gmail_id
            && gid != l.id
        {
            known_locals.insert(l.id.clone());
            remapped.insert(gid, l.id);
        } else {
            known_locals.insert(l.id);
        }
    }
    Ok((remapped, known_locals))
}

fn reapply_local_ops(
    tx: &WriteTx<'_>,
    state: &WriterState,
    account: AccountId,
    start_rev: Rev,
    prepared: &mut [PreparedMessage],
) -> Result<(), StoreError> {
    let landed = state.freshness.landed_since(account, start_rev);
    let queued = tx.read().all_ops(account)?;

    for op in landed {
        apply_label_overlay(prepared, &op.gmail_msg_ids, &op.add, &op.remove);
    }

    for op in queued {
        match op.kind {
            OpKind::Modify => {
                if let Ok(payload) = op.parse_payload::<ModifyOpPayload>() {
                    apply_label_overlay(
                        prepared,
                        &payload.gmail_msg_ids,
                        &payload.add,
                        &payload.remove,
                    );
                }
            }
            OpKind::TrashMessage => {
                if let Ok(payload) = op.parse_payload::<TrashSentOpPayload>() {
                    apply_label_overlay(
                        prepared,
                        &[payload.gmail_msg_id],
                        &[SystemLabel::Trash.label_id()],
                        &[SystemLabel::Inbox.label_id()],
                    );
                }
            }
            OpKind::CreateLabel | OpKind::DraftUpsert | OpKind::DraftDelete => {}
        }
    }
    Ok(())
}

fn apply_label_overlay(
    prepared: &mut [PreparedMessage],
    gmail_ids: &[GmailMessageId],
    add: &[LabelId],
    remove: &[LabelId],
) {
    let set: HashSet<&GmailMessageId> = gmail_ids.iter().collect();
    for item in prepared {
        if set.contains(&item.new_msg.gmail_id) {
            item.new_msg.labels = std::mem::take(&mut item.new_msg.labels)
                .without(remove)
                .and(add);
        }
    }
}

fn relink_unlinked_drafts_to_thread(
    tx: &mut WriteTx<'_>,
    account: AccountId,
    tid: ThreadId,
    gmail_tid: &GmailThreadId,
    thread: &Thread,
) -> Result<(), StoreError> {
    for mut d in tx.read().drafts_for_account(account)? {
        if d.thread.is_none() && d.lifecycle.gmail_thread_id.as_ref() == Some(gmail_tid) {
            let aim = gmail_draft_aim(
                Some(thread),
                &d.subject,
                d.in_reply_to.as_deref(),
                &d.references,
            );
            d.thread = Some(tid);
            d.kind = aim.kind;
            d.target = aim.target;
            tx.put_draft(&d)?;
        }
    }
    Ok(())
}
