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
    explicit_scope(expr).unwrap_or(Scope::Normal)
}

const fn union_scope(a: Scope, b: Scope) -> Scope {
    match (a, b) {
        (Scope::Normal, Scope::Normal) => Scope::Normal,
        (Scope::Trash, Scope::Trash) => Scope::Trash,
        (Scope::Spam, Scope::Spam) => Scope::Spam,
        (Scope::Drafts, Scope::Drafts) => Scope::Drafts,
        (Scope::All | Scope::Drafts, _) | (_, Scope::All | Scope::Drafts) => Scope::All,
        _ => Scope::Anywhere,
    }
}

fn explicit_scope(expr: &Expr) -> Option<Scope> {
    match expr {
        Expr::Term(Term::Flag(Flag::InAnywhere)) => Some(Scope::Anywhere),
        Expr::Term(Term::Flag(Flag::InTrash)) => Some(Scope::Trash),
        Expr::Term(Term::Flag(Flag::InSpam)) => Some(Scope::Spam),
        Expr::Term(Term::Flag(Flag::InDrafts)) => Some(Scope::Drafts),
        Expr::Term(_) | Expr::Not(_) | Expr::Unsupported => None,
        Expr::And(items) => items.iter().filter_map(explicit_scope).reduce(union_scope),
        Expr::Or(items) => {
            if !items.iter().any(|item| explicit_scope(item).is_some()) {
                return None;
            }
            items
                .iter()
                .map(|item| explicit_scope(item).unwrap_or(Scope::Normal))
                .reduce(union_scope)
        }
    }
}

fn admits_scope(msg: &MessageFacts, scope: Scope) -> bool {
    match scope {
        Scope::Normal => msg.is_live(),
        Scope::Trash => !msg.is_draft && msg.has(SystemLabel::Trash),
        Scope::Spam => !msg.is_draft && msg.has(SystemLabel::Spam),
        Scope::Drafts => msg.is_draft,
        Scope::Anywhere => !msg.is_draft,
        Scope::All => true,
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
        Expr::Term(Term::Text { value, .. }) => {
            value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric())
        }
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
        Expr::Term(term) => match_term(term, target, false),
        Expr::Not(inner) => !matches(inner, target),
        Expr::And(items) => items.iter().all(|item| matches(item, target)),
        Expr::Or(items) => items.iter().any(|item| matches(item, target)),
    }
}

pub(super) fn matches_search(expr: &Expr, target: &MatchTarget<'_>) -> bool {
    admits_scope(target.message, scope(expr)) && eval_search(expr, target, false)
}

fn eval_search(expr: &Expr, target: &MatchTarget<'_>, enclosing_explicit: bool) -> bool {
    match expr {
        Expr::Unsupported => false,
        Expr::Term(term) => match_term(term, target, true),
        Expr::Not(inner) => !eval_search(inner, target, true),
        Expr::And(items) => {
            let explicit = enclosing_explicit || explicit_scope(expr).is_some();
            items.iter().all(|item| eval_search(item, target, explicit))
        }
        Expr::Or(items) => {
            if enclosing_explicit {
                items.iter().any(|item| eval_search(item, target, true))
            } else {
                items.iter().any(|item| {
                    admits_scope(target.message, scope(item)) && eval_search(item, target, false)
                })
            }
        }
    }
}

fn match_term(term: &Term, target: &MatchTarget<'_>, token_boundaries: bool) -> bool {
    match term {
        Term::Text {
            field,
            lower,
            prefix,
            ..
        } => match_text(*field, lower, *prefix, token_boundaries, target),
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

fn text_matches(haystack: &str, needle: &str, prefix: bool, token_boundaries: bool) -> bool {
    if !token_boundaries {
        return haystack.contains(needle);
    }
    if needle.is_empty() {
        return true;
    }
    let starts_alnum = needle.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = !prefix
        && needle
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = !starts_alnum
            || haystack[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = !ends_alnum
            || haystack[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

fn match_text(
    field: Field,
    needle: &str,
    prefix: bool,
    token_boundaries: bool,
    target: &MatchTarget<'_>,
) -> bool {
    let hit = |haystack: &str| text_matches(haystack, needle, prefix, token_boundaries);
    match field {
        Field::From => hit(target.sender_lower()),
        Field::To => hit(target.to_lower()),
        Field::Cc => hit(target.cc_lower()),
        Field::Subject => hit(target.subject_lower()),
        Field::Any => {
            hit(target.subject_lower())
                || hit(target.sender_lower())
                || hit(target.to_lower())
                || hit(target.cc_lower())
                || target.body_lower().is_some_and(hit)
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
