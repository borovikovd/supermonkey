use std::cell::OnceCell;
use std::collections::HashMap;

use super::parse::{TokenKind, lex};
use super::{Expr, Field, Flag, Scope, Term};
use crate::model::{Addr, Identity, LabelId, LabelSet, MessageFacts, SystemLabel};

#[derive(Debug)]
pub struct MatchTarget<'a> {
    message: &'a MessageFacts,
    labels: &'a LabelSet,
    body: Option<&'a str>,
    body_lower: OnceCell<String>,
    subject_lower: OnceCell<String>,
    from_lower: OnceCell<String>,
    to_lower: OnceCell<String>,
    cc_lower: OnceCell<String>,
    user_labels: &'a HashMap<LabelId, String>,
    identity: Option<&'a Identity>,
    snoozed: bool,
}

impl<'a> MatchTarget<'a> {
    #[must_use]
    pub const fn rule_with_labels(
        message: &'a MessageFacts,
        labels: &'a LabelSet,
        user_labels: &'a HashMap<LabelId, String>,
        identity: Option<&'a Identity>,
    ) -> Self {
        Self::build(message, labels, None, user_labels, identity, false)
    }

    #[must_use]
    pub const fn search(
        message: &'a MessageFacts,
        body: &'a str,
        user_labels: &'a HashMap<LabelId, String>,
        identity: &'a Identity,
        snoozed: bool,
    ) -> Self {
        Self::build(
            message,
            &message.labels,
            Some(body),
            user_labels,
            Some(identity),
            snoozed,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor populates match context with lazily-lowercased text fields"
    )]
    const fn build(
        message: &'a MessageFacts,
        labels: &'a LabelSet,
        body: Option<&'a str>,
        user_labels: &'a HashMap<LabelId, String>,
        identity: Option<&'a Identity>,
        snoozed: bool,
    ) -> Self {
        Self {
            message,
            labels,
            body,
            body_lower: OnceCell::new(),
            subject_lower: OnceCell::new(),
            from_lower: OnceCell::new(),
            to_lower: OnceCell::new(),
            cc_lower: OnceCell::new(),
            user_labels,
            identity,
            snoozed,
        }
    }

    fn subject_lower(&self) -> &str {
        self.subject_lower
            .get_or_init(|| self.message.subject.to_lowercase())
    }

    fn sender_lower(&self) -> &str {
        self.from_lower
            .get_or_init(|| format_addrs_lower(std::slice::from_ref(&self.message.from)))
    }

    fn to_lower(&self) -> &str {
        self.to_lower
            .get_or_init(|| format_addrs_lower(&self.message.to))
    }

    fn cc_lower(&self) -> &str {
        self.cc_lower
            .get_or_init(|| format_addrs_lower(&self.message.cc))
    }

    fn body_lower(&self) -> Option<&str> {
        self.body
            .map(|b| self.body_lower.get_or_init(|| b.to_lowercase()).as_str())
    }
}

fn push_lower(out: &mut String, s: &str) {
    if s.is_ascii() {
        out.reserve(s.len());
        for b in s.bytes() {
            out.push(char::from(b.to_ascii_lowercase()));
        }
    } else {
        out.extend(s.chars().flat_map(char::to_lowercase));
    }
}

fn format_addrs_lower(addrs: &[Addr]) -> String {
    let mut out = String::new();
    for addr in addrs {
        if let Some(name) = addr.name.as_deref().filter(|n| !n.is_empty()) {
            if !out.is_empty() {
                out.push(' ');
            }
            push_lower(&mut out, name);
        }
        if !out.is_empty() {
            out.push(' ');
        }
        push_lower(&mut out, &addr.email);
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
        Term::Label { value, normalized } => match_label(value, normalized, target),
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
        Field::From => target.sender_lower().contains(needle),
        Field::To => target.to_lower().contains(needle),
        Field::Cc => target.cc_lower().contains(needle),
        Field::Subject => target.subject_lower().contains(needle),
        Field::Any => {
            target.subject_lower().contains(needle)
                || target.sender_lower().contains(needle)
                || target.to_lower().contains(needle)
                || target.cc_lower().contains(needle)
                || target.body_lower().is_some_and(|b| b.contains(needle))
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

fn match_label(want: &str, normalized: &str, target: &MatchTarget<'_>) -> bool {
    target.labels.iter().any(|id| {
        id.as_str().eq_ignore_ascii_case(want)
            || target
                .user_labels
                .get(id)
                .is_some_and(|name| label_matches_normalized(name, normalized))
    })
}

fn label_matches_normalized(name: &str, normalized: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_ascii() && normalized.is_ascii() {
        if trimmed.len() != normalized.len() {
            return false;
        }
        return trimmed.bytes().zip(normalized.bytes()).all(|(a, b)| {
            let norm_a = match a {
                b' ' | b'/' => b'-',
                _ => a.to_ascii_lowercase(),
            };
            norm_a == b
        });
    }
    normalize_label(trimmed) == normalized
}

pub(super) fn normalize_label(name: &str) -> String {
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
