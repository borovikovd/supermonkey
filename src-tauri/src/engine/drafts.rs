use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::db::{Db, DraftAttachmentItem, DraftRecord, MessageRecord, StoreError, WriteTx};
use crate::mime::{
    OutAttachment, Outgoing, QuoteSource, build_mime, data_images_to_cid, forward_quote_html,
    forward_subject, html_to_text, is_valid_email, reply_quote_html, reply_subject, snippet_text,
    text_to_html,
};
use crate::model::ipc::{DraftAttachment, DraftFields};
use crate::model::{
    AccountId, AttachmentId, DraftDefaults, DraftId, DraftKind, DraftLifecycle, DraftStage,
    DraftWait, GmailAttachmentId, Identity, MessageId, Millis, ReplyTarget, Rev, ThreadId,
    addressing,
};

use super::runtime::local_offset_at;

pub(crate) const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DraftFiles {
    root: PathBuf,
}

impl DraftFiles {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("drafts"),
        }
    }

    #[must_use]
    pub fn attachments_dir(&self) -> PathBuf {
        self.root.parent().unwrap_or(&self.root).join("attachments")
    }

    pub fn store_attachment(
        &self,
        draft: &DraftId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<(String, PathBuf), std::io::Error> {
        let att_id = Uuid::new_v4().to_string();
        let path = self.store_carried(draft, &att_id, filename, bytes)?;
        Ok((att_id, path))
    }

    pub fn store_carried(
        &self,
        draft: &DraftId,
        att_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, std::io::Error> {
        if !is_safe_segment(draft.as_str()) || !is_safe_segment(att_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid draft or attachment id",
            ));
        }
        let dir = self.root.join(draft.as_str());
        fs::create_dir_all(&dir)?;
        let clean_name = sanitize_filename(filename);
        let path = dir.join(format!("{att_id}-{clean_name}"));
        fs::write(&path, bytes)?;
        Ok(path)
    }

    pub fn remove_draft_dir(&self, draft: &DraftId) {
        if !is_safe_segment(draft.as_str()) {
            return;
        }
        let dir = self.root.join(draft.as_str());
        if dir.exists()
            && let Err(err) = fs::remove_dir_all(&dir)
        {
            tracing::warn!(error = %err, "failed to remove draft folder");
        }
    }

    pub fn remove_attachment_files(&self, paths: &[String]) {
        let dir = self.attachments_dir();
        for raw in paths {
            let path = Path::new(raw);
            let inside = path.starts_with(&dir)
                && !path
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir));
            if inside && path.exists() {
                super::log_err("remove attachment file", fs::remove_file(path));
            }
        }
    }

    pub fn remove_draft_files(&self, draft: &DraftId, paths: &[String]) {
        if !is_safe_segment(draft.as_str()) {
            return;
        }
        let dir = self.root.join(draft.as_str());
        for raw in paths {
            let path = Path::new(raw);
            let inside = path.starts_with(&dir)
                && !path
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir));
            if inside && path.exists() {
                super::log_err("remove draft attachment file", fs::remove_file(path));
            }
        }
        if dir.exists() {
            let _removed = fs::remove_dir(&dir).is_ok();
        }
    }

    pub fn read_attachment(&self, draft: &DraftId, raw_path: &str) -> Result<Vec<u8>, String> {
        if !is_safe_segment(draft.as_str()) {
            return Err("invalid draft id".to_owned());
        }
        let candidate = Path::new(raw_path);
        if candidate
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err("attachment path is outside storage".to_owned());
        }
        let canonical = fs::canonicalize(candidate).map_err(|err| err.to_string())?;
        let draft_dir = self.root.join(draft.as_str());
        let att_dir = self.attachments_dir();
        let allowed = [&draft_dir, &att_dir]
            .into_iter()
            .any(|dir| fs::canonicalize(dir).is_ok_and(|base| canonical.starts_with(&base)));
        if !allowed {
            return Err("attachment path is outside storage".to_owned());
        }
        fs::read(&canonical).map_err(|err| err.to_string())
    }

    pub fn sweep_orphans(&self, live: &HashSet<DraftId>) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else {
                continue;
            };
            if live.contains(s) {
                continue;
            }
            remove_orphan_entry(&entry.path());
        }
    }

    pub fn sweep_orphan_attachments(&self, live_paths: &HashSet<String>) {
        let dir = self.attachments_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let key = path.to_string_lossy();
            if live_paths.contains(key.as_ref()) {
                continue;
            }
            remove_orphan_entry(&path);
        }
    }
}

fn remove_orphan_entry(path: &Path) {
    let res = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    if let Err(err) = res {
        tracing::warn!(error = %err, "failed to sweep orphan draft entry");
    }
}

fn is_safe_segment(s: &str) -> bool {
    !s.is_empty()
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
        && s != "."
        && s != ".."
}

#[must_use]
pub(crate) fn sanitize_filename(name: &str) -> Cow<'_, str> {
    let clean = !name.is_empty()
        && !name.starts_with('.')
        && name.trim() == name
        && name.chars().take(121).count() <= 120
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '\0'));
    if clean {
        return Cow::Borrowed(name);
    }
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        Cow::Borrowed("attachment")
    } else {
        Cow::Owned(trimmed.chars().take(120).collect())
    }
}

#[must_use]
pub(crate) fn is_blank_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if lower.contains("<img") {
        return false;
    }
    html_to_text(html).trim().is_empty()
}

#[derive(Debug, Clone)]
pub(crate) struct CreateDraftArgs {
    pub(crate) id: DraftId,
    pub(crate) account: AccountId,
    pub(crate) kind: DraftKind,
    pub(crate) reply_all: bool,
    pub(crate) thread: Option<ThreadId>,
    pub(crate) target: Option<MessageId>,
    pub(crate) started_on_latest: bool,
    pub(crate) now: Millis,
}

#[expect(
    clippy::too_many_lines,
    reason = "constructs fresh new, reply, or forward draft with addressing, threading, quote, and carried attachments"
)]
pub(crate) fn build_new_draft(
    db: Db<'_>,
    args: CreateDraftArgs,
) -> Result<DraftRecord, StoreError> {
    let acct = db
        .account(args.account)?
        .ok_or(StoreError::NotFound("account"))?;
    let identity = acct.into_identity();

    if args.kind == DraftKind::New {
        let default_from = Some(identity.default_from());
        let defaults = DraftDefaults {
            from: default_from.clone(),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            body_html: String::new(),
            attachments: Vec::new(),
        };
        return Ok(DraftRecord {
            id: args.id,
            account: args.account,
            kind: DraftKind::New,
            reply_all: false,
            thread: None,
            target: None,
            started_on_latest: false,
            from: default_from,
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
            updated_at: args.now,
            lifecycle: DraftLifecycle::fresh(defaults, None),
            rev: Rev(0),
            in_outbox: false,
        });
    }

    let thread_id = args
        .thread
        .ok_or(StoreError::Invalid("reply has no thread"))?;
    let thread_row = db
        .thread_row(thread_id)?
        .ok_or(StoreError::NotFound("thread"))?;
    let target_msg = resolve_target_message(db, thread_id, args.target)?;

    let (from, to, cc) = match (args.kind, target_msg.as_ref()) {
        (DraftKind::Reply, Some(t)) => {
            let aimed = addressing(
                ReplyTarget {
                    from: &t.from,
                    to: &t.to,
                    cc: &t.cc,
                    reply_to: &t.reply_to,
                },
                &identity,
                args.reply_all,
            );
            (Some(aimed.from), aimed.to, aimed.cc)
        }
        _ => (Some(identity.default_from()), Vec::new(), Vec::new()),
    };

    let base_subject = target_msg
        .as_ref()
        .map_or(thread_row.subject.as_str(), |m| m.subject.as_str());
    let subject = match args.kind {
        DraftKind::Forward => forward_subject(base_subject),
        DraftKind::Reply => reply_subject(base_subject),
        DraftKind::New => String::new(),
    };

    let mut quote_html = None;
    let mut attachments = Vec::new();
    let mut waits_for = None;

    if let Some(target) = &target_msg {
        if target.has_body {
            quote_html = build_target_quote(db, target, args.kind)?;
            if args.kind == DraftKind::Forward {
                attachments = carried_attachments_from_message(db, target.id)?;
            }
        } else {
            waits_for = Some(DraftWait::TargetBody);
            quote_html = (!target.snippet.trim().is_empty())
                .then(|| format_quote(target, args.kind, &text_to_html(&target.snippet)));
        }
    }

    let (target_id, in_reply_to, references) = match target_msg {
        Some(m) => {
            let (irt, refs) = build_threading_headers(m.message_id_hdr, m.references);
            (Some(m.id), irt, refs)
        }
        None => (None, None, Vec::new()),
    };

    let defaults = DraftDefaults {
        from: from.clone(),
        to: to.clone(),
        cc: cc.clone(),
        bcc: Vec::new(),
        subject: subject.clone(),
        body_html: String::new(),
        attachments: attachments.iter().map(|a| a.id.clone()).collect(),
    };
    let mut lifecycle = DraftLifecycle::fresh(defaults, waits_for);
    lifecycle.gmail_thread_id = Some(thread_row.gmail_id);

    Ok(DraftRecord {
        id: args.id,
        account: args.account,
        kind: args.kind,
        reply_all: args.reply_all,
        thread: Some(thread_id),
        target: target_id,
        started_on_latest: args.started_on_latest,
        from,
        to,
        cc,
        bcc: Vec::new(),
        subject,
        body_html: String::new(),
        snippet: String::new(),
        quote_html,
        attachments,
        in_reply_to,
        references,
        updated_at: args.now,
        lifecycle,
        rev: Rev(0),
        in_outbox: false,
    })
}

fn resolve_target_message(
    db: Db<'_>,
    thread: ThreadId,
    target: Option<MessageId>,
) -> Result<Option<MessageRecord>, StoreError> {
    if let Some(mid) = target
        && let Some(msg) = db.message(mid)?
        && msg.thread == thread
    {
        return Ok(Some(msg));
    }
    let mut msgs = db.thread_messages(thread)?;
    let pos = msgs
        .iter()
        .rposition(|m| m.is_live)
        .or_else(|| msgs.iter().rposition(|m| !m.is_draft));
    Ok(pos.map(|i| msgs.swap_remove(i)))
}

fn build_threading_headers(
    message_id_hdr: Option<String>,
    mut refs: Vec<String>,
) -> (Option<String>, Vec<String>) {
    if let Some(mid) = message_id_hdr {
        if !refs.iter().any(|r| r == &mid) {
            refs.push(mid.clone());
        }
        (Some(mid), refs)
    } else {
        (None, refs)
    }
}

fn format_quote(target: &MessageRecord, kind: DraftKind, html: &str) -> String {
    let offset = local_offset_at(target.date);
    let src = QuoteSource {
        from: &target.from,
        to: &target.to,
        cc: &target.cc,
        subject: &target.subject,
        date: target.date,
        html,
    };
    match kind {
        DraftKind::Forward => forward_quote_html(src, offset),
        DraftKind::Reply => reply_quote_html(src, offset),
        DraftKind::New => String::new(),
    }
}

fn build_target_quote(
    db: Db<'_>,
    target: &MessageRecord,
    kind: DraftKind,
) -> Result<Option<String>, StoreError> {
    let Some(body) = db.message_body(target.id)? else {
        return Ok(None);
    };
    let full = match body.quote_html.as_deref() {
        Some(q) if !q.is_empty() => format!("{}{q}", body.html),
        _ => body.html,
    };
    Ok(Some(format_quote(target, kind, &full)))
}

fn carried_attachments_from_message(
    db: Db<'_>,
    msg_id: MessageId,
) -> Result<Vec<DraftAttachmentItem>, StoreError> {
    let atts = db.attachments_for_message(msg_id)?;
    let mut out = Vec::new();
    for att in atts {
        if att.is_inline {
            continue;
        }
        out.push(DraftAttachmentItem {
            id: Uuid::new_v4().to_string(),
            filename: att.filename,
            mime_type: att.mime_type,
            size: att.size,
            path: att.local_path,
            source: Some(att.id),
            gmail_att_id: None,
        });
    }
    Ok(out)
}

pub(crate) fn complete_waiting_drafts_for_message(
    tx: &mut WriteTx<'_>,
    msg_id: MessageId,
) -> Result<Vec<DraftRecord>, StoreError> {
    let Some(target) = tx.read().message(msg_id)? else {
        return Ok(Vec::new());
    };
    let waiting = tx.read().drafts_awaiting_body(msg_id)?;
    let mut ready_to_sync = Vec::new();
    for mut draft in waiting {
        if !draft.lifecycle.finish_wait(DraftWait::TargetBody) {
            continue;
        }
        draft.quote_html = build_target_quote(tx.read(), &target, draft.kind)?;
        if draft.kind == DraftKind::Forward {
            let carried = carried_attachments_from_message(tx.read(), msg_id)?;
            if let DraftStage::Fresh { defaults } = &mut draft.lifecycle.stage {
                defaults
                    .attachments
                    .extend(carried.iter().map(|a| a.id.clone()));
            }
            draft.attachments.extend(carried);
        }
        tx.put_draft(&draft)?;
        let untouched = draft_is_untouched(&draft);
        if (draft.in_outbox || !untouched || draft.lifecycle.is_kept())
            && draft.lifecycle.waits_for.is_none()
        {
            ready_to_sync.push(draft);
        }
    }
    Ok(ready_to_sync)
}

#[must_use]
pub(crate) fn merge_attachments(
    existing: Vec<DraftAttachmentItem>,
    incoming: &[DraftAttachment],
    seen: &[String],
) -> (Vec<DraftAttachmentItem>, Vec<String>) {
    let mut prev_by_id: HashMap<String, (usize, DraftAttachmentItem)> = existing
        .into_iter()
        .enumerate()
        .map(|(i, a)| (a.id.clone(), (i, a)))
        .collect();
    let mut out = Vec::with_capacity(incoming.len());
    let mut dedup = HashSet::with_capacity(incoming.len());

    for item in incoming {
        if !dedup.insert(item.id.as_str()) {
            continue;
        }
        if let Some((_, prev)) = prev_by_id.remove(&item.id) {
            out.push(prev);
        }
    }
    let seen_set: HashSet<&str> = seen.iter().map(String::as_str).collect();
    let mut unseen = Vec::new();
    let mut removed = Vec::new();
    for (idx, prev) in prev_by_id.into_values() {
        if seen_set.contains(prev.id.as_str()) {
            removed.push(prev);
        } else {
            unseen.push((idx, prev));
        }
    }
    unseen.sort_by_key(|(i, _)| *i);
    out.extend(unseen.into_iter().map(|(_, prev)| prev));
    let kept_paths: HashSet<&str> = out.iter().filter_map(|a| a.path.as_deref()).collect();
    let removed_paths: Vec<String> = removed
        .into_iter()
        .filter_map(|a| a.path.filter(|p| !kept_paths.contains(p.as_str())))
        .collect();
    (out, removed_paths)
}

pub(crate) fn apply_update_fields(
    draft: &mut DraftRecord,
    fields: DraftFields,
    seen_attachments: &[String],
    now: Millis,
) -> Vec<String> {
    if fields.from.is_some() {
        draft.from = fields.from;
    }
    draft.to = fields.to;
    draft.cc = fields.cc;
    draft.bcc = fields.bcc;
    draft.subject = fields.subject;
    draft.body_html = fields.body_html;
    let existing = std::mem::take(&mut draft.attachments);
    let (merged, removed_paths) =
        merge_attachments(existing, &fields.attachments, seen_attachments);
    draft.attachments = merged;
    draft.snippet = snippet_text(&draft.body_html);
    draft.updated_at = now;
    draft.lifecycle.gmail_change_skipped = false;
    removed_paths
}

#[must_use]
pub(crate) fn draft_is_untouched(draft: &DraftRecord) -> bool {
    draft.lifecycle.is_untouched(
        draft.content_ref(),
        draft.attachments.iter().map(|a| a.id.as_str()),
        is_blank_html(&draft.body_html),
    )
}

pub(crate) fn validate_sendable(draft: &DraftRecord) -> Result<(), String> {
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

pub(crate) fn build_draft_mime(
    files: &DraftFiles,
    draft: &DraftRecord,
    identity: &Identity,
    now: Millis,
) -> Result<Vec<u8>, String> {
    let default_from;
    let from = if let Some(addr) = &draft.from {
        addr
    } else {
        default_from = identity.default_from();
        &default_from
    };
    let mut out_atts = Vec::with_capacity(draft.attachments.len());
    for att in &draft.attachments {
        let Some(path) = &att.path else {
            return Err(format!("attachment {} is not downloaded yet", att.filename));
        };
        let data = files
            .read_attachment(&draft.id, path)
            .map_err(|err| format!("attachment {} is missing ({err})", att.filename))?;
        out_atts.push(OutAttachment {
            filename: att.filename.clone(),
            mime_type: att.mime_type.clone(),
            data,
        });
    }

    let (body_html, mut inline) = data_images_to_cid(&draft.body_html, &[]);
    let quote_html = draft.quote_html.as_deref().map(|q| {
        let (rewritten, more) = data_images_to_cid(q, &inline);
        inline.extend(more);
        rewritten
    });

    build_mime(&Outgoing {
        from,
        to: &draft.to,
        cc: &draft.cc,
        bcc: &draft.bcc,
        subject: &draft.subject,
        body_html: &body_html,
        quote_html: quote_html.as_deref(),
        in_reply_to: draft.in_reply_to.as_deref(),
        references: &draft.references,
        draft_id: Some(&draft.id),
        attachments: &out_atts,
        inline: &inline,
        date: now,
    })
    .map_err(|e| e.to_string())
}

#[derive(Debug, Clone)]
pub(crate) enum CarriedSource {
    MessageAttachment(AttachmentId),
    GmailDraftAttachment(GmailAttachmentId),
}

#[must_use]
pub(crate) fn has_carried_sources_needing_download(draft: &DraftRecord) -> bool {
    draft
        .attachments
        .iter()
        .any(|a| a.path.is_none() && (a.source.is_some() || a.gmail_att_id.is_some()))
}

#[must_use]
pub(crate) fn carried_sources_needing_download(
    attachments: Vec<DraftAttachmentItem>,
) -> Vec<(String, CarriedSource, String)> {
    attachments
        .into_iter()
        .filter_map(|a| {
            if a.path.is_some() {
                return None;
            }
            if let Some(src) = a.source {
                Some((a.id, CarriedSource::MessageAttachment(src), a.filename))
            } else {
                a.gmail_att_id
                    .map(|gid| (a.id, CarriedSource::GmailDraftAttachment(gid), a.filename))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Addr;

    #[test]
    fn merge_attachments_preserves_unseen_drops_seen_and_ignores_unknown() {
        let existing = vec![
            DraftAttachmentItem {
                id: "a1".to_owned(),
                filename: "removed.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size: 10,
                path: Some("/tmp/removed.txt".to_owned()),
                source: None,
                gmail_att_id: None,
            },
            DraftAttachmentItem {
                id: "a2".to_owned(),
                filename: "late.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                size: 20,
                path: None,
                source: Some(AttachmentId(5)),
                gmail_att_id: None,
            },
            DraftAttachmentItem {
                id: "a3".to_owned(),
                filename: "kept.png".to_owned(),
                mime_type: "image/png".to_owned(),
                size: 30,
                path: Some("/tmp/kept.png".to_owned()),
                source: None,
                gmail_att_id: None,
            },
        ];
        let incoming = vec![
            DraftAttachment {
                id: "a3".to_owned(),
                filename: "kept.png".to_owned(),
                mime_type: "image/png".to_owned(),
                size: 30,
            },
            DraftAttachment {
                id: "forged".to_owned(),
                filename: "secret.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size: 99,
            },
        ];
        let seen = vec!["a1".to_owned(), "a3".to_owned()];
        let (merged, removed_paths) = merge_attachments(existing, &incoming, &seen);
        let ids: Vec<&str> = merged.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["a3", "a2"],
            "keeps requested existing, preserves unseen, drops seen omitted, ignores forged"
        );
        assert_eq!(
            removed_paths,
            vec!["/tmp/removed.txt"],
            "returns removed path for cleanup"
        );
    }

    #[test]
    fn read_attachment_rejects_paths_outside_draft_and_attachment_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let files = DraftFiles::new(dir.path());
        let draft = DraftId("d1".to_owned());
        let (_id, stored) = files.store_attachment(&draft, "ok.txt", b"hello").unwrap();
        assert_eq!(
            files
                .read_attachment(&draft, &stored.to_string_lossy())
                .unwrap(),
            b"hello",
            "reads file stored inside draft directory"
        );

        let outside = dir.path().join("tokens.json");
        fs::write(&outside, b"secret-token").unwrap();
        assert!(
            files
                .read_attachment(&draft, &outside.to_string_lossy())
                .is_err(),
            "rejects sibling file outside draft and attachments directories"
        );

        let other_draft = DraftId("d2".to_owned());
        let (_other_id, other_stored) = files
            .store_attachment(&other_draft, "other.txt", b"private")
            .unwrap();
        assert!(
            files
                .read_attachment(&draft, &other_stored.to_string_lossy())
                .is_err(),
            "rejects attachment belonging to another draft"
        );

        let traversal = format!("{}/../tokens.json", dir.path().join("drafts/d1").display());
        assert!(
            files.read_attachment(&draft, &traversal).is_err(),
            "rejects parent-dir traversal"
        );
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

    #[test]
    fn draft_is_untouched_treats_blank_editor_html_as_empty_and_kept_as_touched() {
        let defaults = DraftDefaults {
            from: Some(Addr::new("me@acme.test")),
            to: vec![Addr::new("bob@x.test")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Hi".to_owned(),
            body_html: String::new(),
            attachments: Vec::new(),
        };
        let mut draft = DraftRecord {
            id: DraftId("d-fresh".to_owned()),
            account: AccountId(1),
            kind: DraftKind::Reply,
            reply_all: false,
            thread: None,
            target: None,
            started_on_latest: true,
            from: defaults.from.clone(),
            to: defaults.to.clone(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: defaults.subject.clone(),
            body_html: "<p><br></p>".to_owned(),
            snippet: String::new(),
            quote_html: None,
            attachments: Vec::new(),
            in_reply_to: None,
            references: Vec::new(),
            updated_at: Millis(0),
            lifecycle: DraftLifecycle::fresh(defaults, None),
            rev: Rev(1),
            in_outbox: false,
        };
        assert!(
            draft_is_untouched(&draft),
            "empty paragraph html is untouched"
        );
        draft.body_html = "<p>Hi</p>".to_owned();
        assert!(!draft_is_untouched(&draft), "text marks draft touched");
        draft.body_html = "<p>&nbsp;</p>".to_owned();
        assert!(
            draft_is_untouched(&draft),
            "nbsp-only html is still untouched"
        );
        draft.lifecycle.keep();
        assert!(!draft_is_untouched(&draft), "kept draft is never untouched");
    }
}
