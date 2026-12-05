use std::collections::HashMap;

use super::parse::{TokenKind, lex};
use super::{Expr, Field, Flag, Scope, Term};
use crate::domain::{Addr, Identity, LabelId, LabelSet, MessageFacts, SystemLabel};

#[derive(Debug)]
pub struct MatchTarget<'a> {
    message: &'a MessageFacts,
    labels: &'a LabelSet,
    body_lower: Option<String>,
    subject_lower: String,
    from_lower: String,
    to_lower: String,
    cc_lower: String,
    user_labels: &'a HashMap<LabelId, String>,
    identity: Option<&'a Identity>,
    snoozed: bool,
}

impl<'a> MatchTarget<'a> {
    #[must_use]
    pub fn rule_with_labels(
        message: &'a MessageFacts,
        labels: &'a LabelSet,
        user_labels: &'a HashMap<LabelId, String>,
        identity: Option<&'a Identity>,
    ) -> Self {
        Self::build(message, labels, None, user_labels, identity, false)
    }

    #[must_use]
    pub fn search(
        message: &'a MessageFacts,
        body: &str,
        user_labels: &'a HashMap<LabelId, String>,
        identity: &'a Identity,
        snoozed: bool,
    ) -> Self {
        Self::build(
            message,
            &message.labels,
            Some(body.to_lowercase()),
            user_labels,
            Some(identity),
            snoozed,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor populates pre-lowercased match fields from thread and message context"
    )]
    fn build(
        message: &'a MessageFacts,
        labels: &'a LabelSet,
        body_lower: Option<String>,
        user_labels: &'a HashMap<LabelId, String>,
        identity: Option<&'a Identity>,
        snoozed: bool,
    ) -> Self {
        Self {
            message,
            labels,
            body_lower,
            subject_lower: message.subject.to_lowercase(),
            from_lower: format_addrs_lower(std::slice::from_ref(&message.from)),
            to_lower: format_addrs_lower(&message.to),
            cc_lower: format_addrs_lower(&message.cc),
            user_labels,
            identity,
            snoozed,
        }
    }
}

fn format_addrs_lower(addrs: &[Addr]) -> String {
    let mut out = String::new();
    for addr in addrs {
        if let Some(name) = addr.name.as_deref().filter(|n| !n.is_empty()) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&name.to_lowercase());
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&addr.email.to_lowercase());
    }
    out
}

pub(super) fn scope(expr: &Expr) -> Scope {
    let mut found = Scope::Normal;
    walk_scope(expr, false, &mut found);
    found
}

fn walk_scope(expr: &Expr, negated: bool, found: &mut Scope) {
    match expr {
        Expr::Term(Term::Flag(flag)) if !negated => match flag {
            Flag::InAnywhere => *found = Scope::Anywhere,
            Flag::InTrash if *found == Scope::Normal => *found = Scope::Trash,
            Flag::InSpam if *found == Scope::Normal => *found = Scope::Spam,
            Flag::InDrafts if *found == Scope::Normal => *found = Scope::Drafts,
            Flag::IsList
            | Flag::IsUnread
            | Flag::IsRead
            | Flag::IsStarred
            | Flag::IsSnoozed
            | Flag::InInbox
            | Flag::InSent
            | Flag::InTrash
            | Flag::InSpam
            | Flag::InDrafts
            | Flag::HasAttachment => {}
        },
        Expr::Term(_) | Expr::Unsupported => {}
        Expr::Not(inner) => walk_scope(inner, !negated, found),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                walk_scope(item, negated, found);
            }
        }
    }
}

pub(super) fn reads_body(expr: &Expr) -> bool {
    match expr {
        Expr::Term(Term::Text {
            field: Field::Any, ..
        }) => true,
        Expr::Term(_) | Expr::Unsupported => false,
        Expr::Not(inner) => reads_body(inner),
        Expr::And(items) | Expr::Or(items) => items.iter().any(reads_body),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRequirement {
    Any,
    OnlyList,
    ExcludeList,
    Impossible,
}

impl ListRequirement {
    #[must_use]
    const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Impossible, _)
            | (_, Self::Impossible)
            | (Self::OnlyList, Self::ExcludeList)
            | (Self::ExcludeList, Self::OnlyList) => Self::Impossible,
            (Self::Any, x) | (x, Self::Any) => x,
            (Self::OnlyList, Self::OnlyList) => Self::OnlyList,
            (Self::ExcludeList, Self::ExcludeList) => Self::ExcludeList,
        }
    }

    #[must_use]
    const fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Impossible, x) | (x, Self::Impossible) => x,
            (Self::OnlyList, Self::OnlyList) => Self::OnlyList,
            (Self::ExcludeList, Self::ExcludeList) => Self::ExcludeList,
            (Self::Any, _)
            | (_, Self::Any)
            | (Self::OnlyList, Self::ExcludeList)
            | (Self::ExcludeList, Self::OnlyList) => Self::Any,
        }
    }
}

pub(super) fn list_requirement(expr: &Expr) -> ListRequirement {
    list_req(expr, false)
}

fn list_req(expr: &Expr, negated: bool) -> ListRequirement {
    match expr {
        Expr::Term(Term::Flag(Flag::IsList)) => {
            if negated {
                ListRequirement::ExcludeList
            } else {
                ListRequirement::OnlyList
            }
        }
        Expr::Not(inner) => list_req(inner, !negated),
        Expr::And(items) => combine_list_req(items, negated, !negated),
        Expr::Or(items) => combine_list_req(items, negated, negated),
        Expr::Term(_) | Expr::Unsupported => ListRequirement::Any,
    }
}

fn combine_list_req(items: &[Expr], negated: bool, conjunctive: bool) -> ListRequirement {
    if items.is_empty() {
        return ListRequirement::Any;
    }
    if conjunctive {
        items.iter().fold(ListRequirement::Any, |acc, item| {
            acc.and(list_req(item, negated))
        })
    } else {
        items
            .iter()
            .map(|item| list_req(item, negated))
            .reduce(ListRequirement::or)
            .unwrap_or(ListRequirement::Any)
    }
}

pub(super) fn needs_post_filter(expr: &Expr) -> bool {
    match expr {
        Expr::Term(Term::Text { .. }) => false,
        Expr::Unsupported | Expr::Term(_) | Expr::Not(_) => true,
        Expr::And(items) | Expr::Or(items) => items.iter().any(needs_post_filter),
    }
}

pub(super) fn into_highlight_terms(expr: Expr) -> Vec<String> {
    let mut out = Vec::new();
    collect_highlights(expr, false, &mut out);
    out
}

fn collect_highlights(expr: Expr, negated: bool, out: &mut Vec<String>) {
    match expr {
        Expr::Term(Term::Text {
            field: Field::Any | Field::Subject,
            value,
            ..
        }) if !negated => {
            if !value.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(&value)) {
                out.push(value);
            }
        }
        Expr::Term(_) | Expr::Unsupported => {}
        Expr::Not(inner) => collect_highlights(*inner, !negated, out),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_highlights(item, negated, out);
            }
        }
    }
}

pub(super) fn to_fts5(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Term(Term::Text {
            field,
            value,
            prefix,
            ..
        }) => fts_term(*field, value, *prefix),
        Expr::Term(_) | Expr::Not(_) | Expr::Unsupported => None,
        Expr::And(items) => {
            let parts: Vec<String> = items.iter().filter_map(to_fts5).collect();
            (!parts.is_empty()).then(|| format!("({})", parts.join(" AND ")))
        }
        Expr::Or(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(to_fts5(item)?);
            }
            (!parts.is_empty()).then(|| format!("({})", parts.join(" OR ")))
        }
    }
}

fn fts_term(field: Field, value: &str, prefix: bool) -> Option<String> {
    let tokens: Vec<&str> = value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let col = match field {
        Field::Any => "{from_text to_text cc_text subject body}",
        Field::From => "from_text",
        Field::To => "to_text",
        Field::Cc => "cc_text",
        Field::Subject => "subject",
    };
    let last_idx = tokens.len() - 1;
    let terms: Vec<String> = tokens
        .iter()
        .enumerate()
        .map(|(i, tok)| {
            let escaped = tok.replace('"', "\"\"");
            if prefix && i == last_idx {
                format!("\"{escaped}\"*")
            } else {
                format!("\"{escaped}\"")
            }
        })
        .collect();
    Some(format!("{col} : {}", terms.join(" + ")))
}

pub(super) fn matches(expr: &Expr, target: &MatchTarget<'_>) -> bool {
    match expr {
        Expr::Unsupported => false,
        Expr::Term(term) => match_term(term, target),
        Expr::Not(inner) => !matches(inner, target),
        Expr::And(items) => items.iter().all(|item| matches(item, target)),
        Expr::Or(items) => items.iter().any(|item| matches(item, target)),
    }
}

fn match_term(term: &Term, target: &MatchTarget<'_>) -> bool {
    match term {
        Term::Text { field, lower, .. } => match_text(*field, lower, target),
        Term::Me(field) => match_me(*field, target),
        Term::Label(name) => match_label(name, target),
        Term::Flag(flag) => match flag {
            Flag::IsList => target.message.is_list,
            Flag::IsUnread => target.message.has(SystemLabel::Unread),
            Flag::IsRead => !target.message.has(SystemLabel::Unread),
            Flag::IsStarred => target.message.has(SystemLabel::Starred),
            Flag::IsSnoozed => target.snoozed,
            Flag::InInbox => target.message.has(SystemLabel::Inbox),
            Flag::InSent => target.message.has(SystemLabel::Sent),
            Flag::InTrash => target.message.has(SystemLabel::Trash),
            Flag::InSpam => target.message.has(SystemLabel::Spam),
            Flag::InDrafts => target.message.is_draft,
            Flag::InAnywhere => true,
            Flag::HasAttachment => target.message.has_attachments,
        },
        Term::Category(cat) => target.labels.iter().any(|l| {
            l.as_str().split_at_checked(9).is_some_and(|(head, rest)| {
                head.eq_ignore_ascii_case("CATEGORY_") && rest.eq_ignore_ascii_case(cat)
            })
        }),
        Term::After(ms) => target.message.date >= *ms,
        Term::Before(ms) => target.message.date < *ms,
    }
}

fn match_text(field: Field, needle: &str, target: &MatchTarget<'_>) -> bool {
    match field {
        Field::From => target.from_lower.contains(needle),
        Field::To => target.to_lower.contains(needle),
        Field::Cc => target.cc_lower.contains(needle),
        Field::Subject => target.subject_lower.contains(needle),
        Field::Any => {
            target.subject_lower.contains(needle)
                || target.from_lower.contains(needle)
                || target.to_lower.contains(needle)
                || target.cc_lower.contains(needle)
                || target
                    .body_lower
                    .as_deref()
                    .is_some_and(|b| b.contains(needle))
        }
    }
}

fn match_me(field: Field, target: &MatchTarget<'_>) -> bool {
    let Some(identity) = target.identity else {
        return false;
    };
    match field {
        Field::From => identity.is_mine(&target.message.from.email),
        Field::To => target.message.to.iter().any(|a| identity.is_mine(&a.email)),
        Field::Cc => target.message.cc.iter().any(|a| identity.is_mine(&a.email)),
        Field::Any | Field::Subject => false,
    }
}

fn match_label(want: &str, target: &MatchTarget<'_>) -> bool {
    let normalized = normalize_label(want);
    target.labels.iter().any(|id| {
        id.as_str().eq_ignore_ascii_case(want)
            || target
                .user_labels
                .get(id)
                .is_some_and(|name| normalize_label(name) == normalized)
    })
}

fn normalize_label(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c == ' ' || c == '/' { '-' } else { c })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PruneKind {
    LParen,
    RParen,
    Minus,
    BoolOp,
    Other,
}

#[must_use]
pub fn gmail_query(raw: &str) -> String {
    let mut kept: Vec<(PruneKind, &str)> = Vec::new();
    for tok in lex(raw) {
        if matches!(tok.kind, TokenKind::Word(w) if w.eq_ignore_ascii_case("is:list")) {
            while matches!(kept.last(), Some((PruneKind::Minus, _))) {
                kept.pop();
            }
            continue;
        }
        let kind = match tok.kind {
            TokenKind::LParen => PruneKind::LParen,
            TokenKind::RParen => PruneKind::RParen,
            TokenKind::Minus => PruneKind::Minus,
            TokenKind::Word("OR" | "AND") => PruneKind::BoolOp,
            TokenKind::Word(_) | TokenKind::Quoted(_) => PruneKind::Other,
        };
        kept.push((kind, &raw[tok.start..tok.end]));
    }

    loop {
        let before = kept.len();
        kept = prune_pass(&kept);
        if kept.len() == before {
            break;
        }
    }

    let mut out = String::new();
    for (idx, &(kind, slice)) in kept.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|p| kept.get(p));
        let need_space = idx > 0
            && kind != PruneKind::RParen
            && !matches!(
                prev.map(|(k, _)| *k),
                Some(PruneKind::LParen | PruneKind::Minus)
            );
        if need_space {
            out.push(' ');
        }
        out.push_str(slice);
    }
    out
}

fn prune_pass<'a>(items: &[(PruneKind, &'a str)]) -> Vec<(PruneKind, &'a str)> {
    let mut out: Vec<(PruneKind, &'a str)> = Vec::with_capacity(items.len());
    let mut i = 0;
    while i < items.len() {
        let (kind, slice) = items[i];
        let next = items.get(i + 1).map(|(k, _)| *k);
        if kind == PruneKind::LParen && next == Some(PruneKind::RParen) {
            while matches!(out.last(), Some((PruneKind::Minus, _))) {
                out.pop();
            }
            i += 2;
            continue;
        }
        if kind == PruneKind::Minus
            && matches!(next, None | Some(PruneKind::RParen | PruneKind::Minus))
        {
            i += 1;
            continue;
        }
        if kind == PruneKind::BoolOp {
            let prev = out.last().map(|(k, _)| *k);
            let prev_missing = matches!(
                prev,
                None | Some(PruneKind::LParen | PruneKind::Minus | PruneKind::BoolOp)
            );
            let next_missing = matches!(next, None | Some(PruneKind::RParen));
            if prev_missing || next_missing {
                i += 1;
                continue;
            }
        }
        out.push((kind, slice));
        i += 1;
    }
    out
}
