use super::{PinKind, SplitId, SplitKind, SystemLabel};
use crate::spec::mail::MessageFacts;

pub const IMPORTANT_POSITION: i32 = 10_000;
pub const OTHER_POSITION: i32 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StarterSplit {
    pub name: &'static str,
    pub query: &'static str,
}

pub const STARTER_SPLITS: [StarterSplit; 4] = [
    StarterSplit {
        name: "Newsletters",
        query: "is:list",
    },
    StarterSplit {
        name: "Promotions",
        query: "label:CATEGORY_PROMOTIONS",
    },
    StarterSplit {
        name: "Social",
        query: "label:CATEGORY_SOCIAL",
    },
    StarterSplit {
        name: "Updates",
        query: "label:CATEGORY_UPDATES",
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub id: SplitId,
    pub name: String,
    pub kind: SplitKind,
    pub position: i32,
    pub query: String,
    pub enabled: bool,
    pub hide_when_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub kind: PinKind,
    pub value: String,
    pub split: SplitId,
}

impl Pin {
    #[must_use]
    pub fn new(kind: PinKind, value: &str, split: SplitId) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        Some(Self {
            kind,
            value: normalized,
            split,
        })
    }
}

#[must_use]
pub const fn split_position(kind: SplitKind, index: i32) -> i32 {
    match kind {
        SplitKind::Custom => index,
        SplitKind::Important => IMPORTANT_POSITION,
        SplitKind::Other => OTHER_POSITION,
    }
}

#[must_use]
pub fn email_domain(email: &str) -> Option<String> {
    let (_, domain) = email.trim().rsplit_once('@')?;
    let domain = domain.trim().to_ascii_lowercase();
    (!domain.is_empty()).then_some(domain)
}

#[must_use]
pub fn is_person_to_person(message: &MessageFacts) -> bool {
    if message.is_list {
        return false;
    }
    !message
        .labels
        .iter()
        .any(|l| SystemLabel::is_non_personal_category(l.as_str()))
}
