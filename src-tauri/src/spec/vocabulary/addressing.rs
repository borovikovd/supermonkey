use std::collections::HashSet;

use super::{Addr, Identity};

#[derive(Debug, Clone, Copy)]
pub struct ReplyTarget<'a> {
    pub from: &'a Addr,
    pub to: &'a [Addr],
    pub cc: &'a [Addr],
    pub reply_to: &'a [Addr],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addressing {
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
}

#[must_use]
pub fn addressing(target: ReplyTarget<'_>, identity: &Identity, reply_all: bool) -> Addressing {
    let from = pick_from(target, identity);
    let from_is_mine = identity.is_mine(&target.from.email);
    let mut seen: HashSet<String> = HashSet::new();
    let mut to = Vec::new();
    let mut cc = Vec::new();

    if !target.reply_to.is_empty() {
        push_unique(&mut to, target.reply_to, &mut seen, None);
    } else if from_is_mine {
        push_unique(&mut to, target.to, &mut seen, None);
        if to.is_empty() {
            push_unique(&mut to, std::slice::from_ref(target.from), &mut seen, None);
        }
    } else {
        push_unique(&mut to, std::slice::from_ref(target.from), &mut seen, None);
    }

    if reply_all {
        let exclude_mine = Some(identity);
        if !from_is_mine || !target.reply_to.is_empty() {
            push_unique(&mut cc, target.to, &mut seen, exclude_mine);
        }
        push_unique(&mut cc, target.cc, &mut seen, exclude_mine);
    }

    Addressing { from, to, cc }
}

fn pick_from(target: ReplyTarget<'_>, identity: &Identity) -> Addr {
    for addr in target
        .to
        .iter()
        .chain(target.cc)
        .chain(std::iter::once(target.from))
    {
        if let Some(found) = identity.send_as_for(&addr.email) {
            return found;
        }
    }
    identity.default_from()
}

fn push_unique(
    out: &mut Vec<Addr>,
    addrs: &[Addr],
    seen: &mut HashSet<String>,
    skip_mine: Option<&Identity>,
) {
    for addr in addrs {
        if skip_mine.is_some_and(|id| id.is_mine(&addr.email)) {
            continue;
        }
        let key = addr.key();
        if !key.is_empty() && seen.insert(key) {
            out.push(addr.clone());
        }
    }
}

#[must_use]
pub fn is_forward_subject(subject: &str) -> bool {
    let s = subject.trim_start();
    s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("fwd:"))
        || s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("fw:"))
}
