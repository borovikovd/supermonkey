use std::collections::HashSet;

use crate::db::{
    AccountRecord, Db, DraftRecord, MessageRecord, OutboxRecord, StoreError, ThreadRow,
};
use crate::model::ipc::{
    AccountInfo, AccountSummary, AppState, AttachmentInfo, ConversationData, DraftAttachment,
    DraftState, DraftSummary, GlobalSettings, LabelInfo, ListEntry, ListQuery, ListRow,
    ListSnapshot, MessageAddr, MessageSummary, Notice, OutboxRow, SendAs, SplitInfo, UndoEntryInfo,
    avatar_hue,
};
use crate::model::query::Query;
use crate::model::{AccountId, DraftId, Identity, Rev, SettingKey, SystemLabel, ThreadId, View};

use super::listings::ListingState;
use super::runtime::Clock;

const INITIAL_ROW_WINDOW: usize = 60;

pub(crate) fn project_app_state(db: Db<'_>, online: bool) -> Result<AppState, StoreError> {
    let records = db.accounts()?;
    let mut accounts = Vec::with_capacity(records.len());
    for rec in records {
        accounts.push(project_account_info(db, rec)?);
    }
    let remote_images = db.setting_is_on(None, SettingKey::RemoteImages)?;
    Ok(AppState {
        accounts,
        settings: GlobalSettings { remote_images },
        online,
    })
}

fn project_account_info(db: Db<'_>, rec: AccountRecord) -> Result<AccountInfo, StoreError> {
    let inbox_unread = db.inbox_unread(rec.id)?;
    let muted = db.setting_is_on(Some(rec.id), SettingKey::Muted)?;
    let send_as = rec
        .send_as
        .into_iter()
        .map(|s| SendAs {
            email: s.email,
            name: s.display_name,
        })
        .collect();
    Ok(AccountInfo {
        id: rec.id,
        email: rec.email,
        name: rec.display_name,
        hue: avatar_hue(rec.hue).to_owned(),
        inbox_unread,
        needs_signin: rec.needs_signin,
        muted,
        sync_status: rec.sync_status,
        send_as,
    })
}

pub(crate) fn project_account_summary(
    db: Db<'_>,
    account: AccountId,
) -> Result<Option<AccountSummary>, StoreError> {
    let Some(rec) = db.account(account)? else {
        return Ok(None);
    };
    let info = project_account_info(db, rec)?;
    let labels = db
        .labels(account)?
        .into_iter()
        .map(|l| LabelInfo {
            id: l.id,
            name: l.name,
            system: l.system,
        })
        .collect();
    let splits = db
        .splits(account)?
        .into_iter()
        .map(|s| SplitInfo {
            id: s.id,
            name: s.name,
            kind: s.kind,
            query: s.query,
            enabled: s.enabled,
            hide_when_empty: s.hide_when_empty,
        })
        .collect();
    let outbox = db
        .outbox_for_account(account)?
        .into_iter()
        .map(project_outbox_row)
        .collect();
    let undo = db
        .undo_entries(account)?
        .into_iter()
        .map(|u| UndoEntryInfo {
            id: u.id,
            outbox: u.outbox,
        })
        .collect();
    let notices = db
        .notices(account)?
        .into_iter()
        .map(|n| Notice {
            id: n.id,
            kind: n.kind,
            message: n.message,
            draft: n.draft,
            thread: n.thread,
        })
        .collect();
    Ok(Some(AccountSummary {
        rev: db.rev()?,
        account: info,
        labels,
        splits,
        outbox,
        undo,
        notices,
        queued_ops: db.ops_count(account)?,
    }))
}

pub(crate) fn project_list(
    db: Db<'_>,
    key: &ListQuery,
    listing: &ListingState,
    clock: &Clock,
) -> Result<ListSnapshot, StoreError> {
    match key {
        ListQuery::View {
            account,
            view: View::Drafts,
        } => project_drafts_list(db, *account),
        ListQuery::View { account, view } => project_view_list(db, *account, view, listing),
        ListQuery::Search { account, query } => {
            project_search_list(db, *account, query, listing, clock)
        }
    }
}

fn project_drafts_list(db: Db<'_>, account: AccountId) -> Result<ListSnapshot, StoreError> {
    let rev = db.rev()?;
    let drafts = db.drafts_list(account)?;
    let ids = drafts
        .iter()
        .map(|d| ListEntry {
            key: d.id.0.clone(),
            split: None,
        })
        .collect();
    let rows = drafts
        .into_iter()
        .take(INITIAL_ROW_WINDOW)
        .map(draft_to_row)
        .collect();
    Ok(ListSnapshot {
        rev,
        ids,
        rows,
        searching: false,
        needs_gmail: false,
        looks_in_trash: false,
        terms: Vec::new(),
        more: false,
        oldest_hit: None,
    })
}

fn project_view_list(
    db: Db<'_>,
    account: AccountId,
    view: &View,
    listing: &ListingState,
) -> Result<ListSnapshot, StoreError> {
    let rev = db.rev()?;
    let ordered = db.view_threads(account, view)?;
    let remote_set: HashSet<ThreadId> = listing.remote_hits.iter().copied().collect();
    let oldest_hit = oldest_hit_key(ordered.iter().map(|(tid, _)| *tid), &remote_set);
    let is_inbox = matches!(view, View::Inbox);
    let ids: Vec<ListEntry> = ordered
        .iter()
        .map(|(tid, split)| ListEntry {
            key: tid.0.to_string(),
            split: is_inbox.then_some(*split).flatten(),
        })
        .collect();
    let window: Vec<ThreadId> = ordered
        .iter()
        .take(INITIAL_ROW_WINDOW)
        .map(|(tid, _)| *tid)
        .collect();
    let rows = initial_thread_rows(db, &window)?;
    Ok(ListSnapshot {
        rev,
        ids,
        rows,
        searching: listing.searching,
        needs_gmail: false,
        looks_in_trash: matches!(view, View::Trash | View::Spam),
        terms: Vec::new(),
        more: listing.more,
        oldest_hit,
    })
}

fn project_search_list(
    db: Db<'_>,
    account: AccountId,
    query: &str,
    listing: &ListingState,
    clock: &Clock,
) -> Result<ListSnapshot, StoreError> {
    let rev = db.rev()?;
    let parsed = Query::parse_search(query, &clock.local_now());
    let ordered = db.search_threads(account, &parsed, &listing.remote_hits)?;
    let remote_set: HashSet<ThreadId> = listing.remote_hits.iter().copied().collect();
    let oldest_hit = oldest_hit_key(ordered.iter().copied(), &remote_set);
    let ids = ordered
        .iter()
        .map(|id| ListEntry {
            key: id.0.to_string(),
            split: None,
        })
        .collect();
    let rows = initial_thread_rows(db, &ordered[..ordered.len().min(INITIAL_ROW_WINDOW)])?;
    let needs_gmail = parsed.needs_gmail();
    let looks_in_trash = parsed.looks_in_trash();
    Ok(ListSnapshot {
        rev,
        ids,
        rows,
        searching: listing.searching,
        needs_gmail,
        looks_in_trash,
        terms: parsed.into_highlight_terms(),
        more: listing.more,
        oldest_hit,
    })
}

fn initial_thread_rows(db: Db<'_>, tids: &[ThreadId]) -> Result<Vec<ListRow>, StoreError> {
    Ok(db
        .thread_rows(tids)?
        .into_iter()
        .map(thread_to_row)
        .collect())
}

fn oldest_hit_key(
    ordered: impl DoubleEndedIterator<Item = ThreadId>,
    remote_set: &HashSet<ThreadId>,
) -> Option<String> {
    if remote_set.is_empty() {
        return None;
    }
    ordered
        .rev()
        .find(|tid| remote_set.contains(tid))
        .map(|tid| tid.0.to_string())
}

#[expect(
    clippy::too_many_lines,
    reason = "projects a thread conversation with messages, attachments, drafts, and pending outbox items"
)]
pub(crate) fn project_conversation(
    db: Db<'_>,
    thread: ThreadId,
    trash_mode: bool,
) -> Result<(Option<AccountId>, ConversationData), StoreError> {
    let rev = db.rev()?;
    let Some(view) = db.conversation(thread, trash_mode)? else {
        return Ok((
            None,
            ConversationData {
                thread,
                subject: String::new(),
                messages: Vec::new(),
                drafts: Vec::new(),
                outbox: Vec::new(),
                gone: true,
                rev,
            },
        ));
    };
    let account = view.thread.account;
    let identity = db.account(account)?.map_or_else(
        || Identity::new(String::new(), String::new(), Vec::new()),
        AccountRecord::into_identity,
    );
    let outbox_rows = db.outbox_for_thread(thread)?;
    let outbox = if outbox_rows.is_empty() {
        Vec::new()
    } else {
        let landed_gids: HashSet<&crate::model::GmailMessageId> =
            view.messages.iter().map(|(m, _)| &m.gmail_id).collect();
        outbox_rows
            .into_iter()
            .filter(|o| {
                !(o.item.state == crate::model::OutboxState::Sent
                    && o.item
                        .sent_message_id
                        .as_ref()
                        .is_some_and(|gmid| landed_gids.contains(gmid)))
            })
            .map(project_outbox_row)
            .collect()
    };
    let mut messages = Vec::with_capacity(view.messages.len());
    for (msg, att_recs) in view.messages {
        let atts = att_recs
            .into_iter()
            .map(|a| AttachmentInfo {
                id: a.id,
                filename: a.filename,
                mime_type: a.mime_type,
                size: a.size,
                inline: a.is_inline,
            })
            .collect();
        messages.push(project_message_summary(msg, &identity, atts));
    }
    let drafts = db
        .drafts_on_thread(thread)?
        .into_iter()
        .map(|d| DraftSummary {
            id: d.id,
            kind: d.kind,
            target: d.target,
            started_on_latest: d.started_on_latest,
            to: d.to,
            snippet: d.snippet,
            updated_at: d.updated_at,
        })
        .collect();
    Ok((
        Some(account),
        ConversationData {
            thread,
            subject: view.thread.subject,
            messages,
            drafts,
            outbox,
            gone: false,
            rev: view.thread.rev.max(rev),
        },
    ))
}

fn project_message_summary(
    msg: MessageRecord,
    identity: &Identity,
    attachments: Vec<AttachmentInfo>,
) -> MessageSummary {
    let to_addr = |a: crate::model::Addr| {
        let me = identity.is_mine(&a.email);
        MessageAddr {
            name: a.name,
            email: a.email,
            me,
        }
    };
    MessageSummary {
        id: msg.id,
        from: to_addr(msg.from),
        to: msg.to.into_iter().map(to_addr).collect(),
        cc: msg.cc.into_iter().map(to_addr).collect(),
        bcc: msg.bcc.into_iter().map(to_addr).collect(),
        subject: msg.subject,
        snippet: msg.snippet,
        date: msg.date,
        unread: msg.labels.has(SystemLabel::Unread),
        starred: msg.labels.has(SystemLabel::Starred),
        has_body: msg.has_body,
        attachments,
        rev: msg.rev,
    }
}

pub(crate) fn project_draft(
    db: Db<'_>,
    draft: DraftId,
    rev: Rev,
) -> Result<DraftState, StoreError> {
    let rec = db.draft(&draft)?;
    Ok(project_draft_record(rec, draft, rev))
}

pub(crate) fn project_draft_record(
    rec: Option<DraftRecord>,
    draft: DraftId,
    rev: Rev,
) -> DraftState {
    let Some(rec) = rec else {
        return DraftState {
            id: draft,
            account: AccountId(0),
            kind: crate::model::DraftKind::New,
            reply_all: false,
            thread: None,
            target: None,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            body_html: String::new(),
            quote_html: None,
            attachments: Vec::new(),
            gone: true,
            rev,
        };
    };
    let gone = rec.in_outbox;
    let attachments = if gone {
        Vec::new()
    } else {
        rec.attachments
            .into_iter()
            .map(|a| DraftAttachment {
                id: a.id,
                filename: a.filename,
                mime_type: a.mime_type,
                size: a.size,
            })
            .collect()
    };
    DraftState {
        id: rec.id,
        account: rec.account,
        kind: rec.kind,
        reply_all: rec.reply_all,
        thread: rec.thread,
        target: rec.target,
        from: rec.from,
        to: rec.to,
        cc: rec.cc,
        bcc: rec.bcc,
        subject: rec.subject,
        body_html: rec.body_html,
        quote_html: rec.quote_html,
        attachments,
        gone,
        rev: rec.rev,
    }
}

fn project_outbox_row(rec: OutboxRecord) -> OutboxRow {
    OutboxRow {
        id: rec.item.id,
        account: rec.item.account,
        draft: rec.item.draft,
        thread: rec.item.thread,
        state: rec.item.state,
        undo_requested: rec.item.undo_requested,
        toast_closed: rec.item.toast_closed,
        delayed: rec.item.delayed,
        to: rec.to,
        snippet: rec.snippet,
        subject: rec.subject,
        undo_entry: rec.undo_entry,
    }
}

fn thread_to_row(row: ThreadRow) -> ListRow {
    let starred = row
        .labels
        .iter()
        .any(|l| l.as_str() == SystemLabel::Starred.id());
    ListRow {
        key: row.id.0.to_string(),
        thread: Some(row.id),
        draft: None,
        sender: row.sender,
        sender_email: row.sender_email,
        subject: row.subject,
        snippet: row.snippet,
        time: row.sort_time,
        unread: row.unread,
        starred,
        has_attachments: row.has_attachments,
        message_count: row.message_count,
        labels: row.labels,
        snooze_until: row.snooze_until,
        split: row.split,
        rev: row.rev,
    }
}

fn draft_to_row(d: DraftRecord) -> ListRow {
    let sender = if d.to.is_empty() {
        "Draft".to_owned()
    } else {
        let mut out = String::new();
        for (idx, a) in d.to.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            out.push_str(
                a.name
                    .as_deref()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&a.email),
            );
        }
        out
    };
    let sender_email =
        d.to.into_iter()
            .next()
            .map_or_else(String::new, |a| a.email);
    let has_attachments = !d.attachments.is_empty();
    ListRow {
        key: d.id.0.clone(),
        thread: d.thread,
        draft: Some(d.id),
        sender,
        sender_email,
        subject: d.subject,
        snippet: d.snippet,
        time: d.updated_at,
        unread: false,
        starred: false,
        has_attachments,
        message_count: 1,
        labels: Vec::new(),
        snooze_until: None,
        split: None,
        rev: d.rev,
    }
}

pub(crate) fn fetch_rows(
    db: Db<'_>,
    drafts: bool,
    keys: Vec<String>,
) -> Result<Vec<ListRow>, StoreError> {
    if drafts {
        let ids: Vec<DraftId> = keys.into_iter().map(DraftId).collect();
        return Ok(db
            .drafts_by_ids(&ids)?
            .into_iter()
            .map(draft_to_row)
            .collect());
    }
    let tids: Vec<ThreadId> = keys
        .iter()
        .filter_map(|k| k.parse::<i64>().ok().map(ThreadId))
        .collect();
    Ok(db
        .thread_rows(&tids)?
        .into_iter()
        .map(thread_to_row)
        .collect())
}
