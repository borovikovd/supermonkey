use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, de};

use crate::mime::WirePart;
use crate::model::{
    FilterId, GmailDraftId, GmailMessageId, GmailThreadId, HistoryId, LabelId, Millis, PageToken,
    SystemLabel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Full,
    Metadata,
    Minimal,
}

impl Format {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Metadata => "metadata",
            Self::Minimal => "minimal",
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ThreadQuery<'a> {
    pub q: Option<&'a str>,
    pub label_id: Option<&'a LabelId>,
    pub include_spam_trash: bool,
    pub max_results: Option<u32>,
    pub page_token: Option<&'a PageToken>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub email_address: String,
    pub history_id: HistoryId,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAs {
    #[serde(rename = "sendAsEmail")]
    pub email: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub is_primary: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LabelType {
    System,
    #[default]
    User,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub id: LabelId,
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: LabelType,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: GmailMessageId,
    #[serde(default)]
    pub thread_id: Option<GmailThreadId>,
    #[serde(default)]
    pub label_ids: Vec<LabelId>,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub history_id: Option<HistoryId>,
    #[serde(default, deserialize_with = "opt_millis")]
    pub internal_date: Option<Millis>,
    #[serde(default)]
    pub payload: Option<WirePart>,
}

impl Message {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.payload
            .as_ref()?
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: GmailThreadId,
    #[serde(default)]
    pub history_id: Option<HistoryId>,
    #[serde(default)]
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRef {
    pub id: GmailThreadId,
    #[serde(default)]
    pub history_id: Option<HistoryId>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPage {
    #[serde(default)]
    pub threads: Vec<ThreadRef>,
    #[serde(default)]
    pub next_page_token: Option<PageToken>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistoryMessageRef {
    pub message: Message,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    pub id: HistoryId,
    #[serde(default)]
    pub messages_added: Vec<HistoryMessageRef>,
    #[serde(default)]
    pub messages_deleted: Vec<HistoryMessageRef>,
    #[serde(default)]
    pub labels_added: Vec<HistoryMessageRef>,
    #[serde(default)]
    pub labels_removed: Vec<HistoryMessageRef>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    #[serde(default)]
    pub history: Vec<HistoryRecord>,
    #[serde(default)]
    pub history_id: Option<HistoryId>,
    #[serde(default)]
    pub next_page_token: Option<PageToken>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Draft {
    pub id: GmailDraftId,
    #[serde(default)]
    pub message: Option<Message>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftPage {
    #[serde(default)]
    pub drafts: Vec<Draft>,
    #[serde(default)]
    pub next_page_token: Option<PageToken>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Filter {
    pub id: FilterId,
    #[serde(default)]
    pub criteria: FilterCriteria,
    #[serde(default)]
    pub action: FilterAction,
}

impl Filter {
    #[must_use]
    pub fn blocked_sender(&self) -> Option<&str> {
        let from = self.criteria.from.as_deref()?;
        let trashes = self
            .action
            .add_label_ids
            .iter()
            .any(|l| l.as_str() == SystemLabel::Trash.id());
        (trashes && !from.trim().is_empty() && self.criteria.narrowed_by.is_empty()).then_some(from)
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct FilterCriteria {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(flatten)]
    pub narrowed_by: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterAction {
    #[serde(default)]
    pub add_label_ids: Vec<LabelId>,
    #[serde(default)]
    pub remove_label_ids: Vec<LabelId>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SendAsList {
    #[serde(default, rename = "sendAs")]
    pub(super) send_as: Vec<SendAs>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct LabelList {
    #[serde(default)]
    pub(super) labels: Vec<Label>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct FilterList {
    #[serde(default)]
    pub(super) filter: Vec<Filter>,
}

fn opt_millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Millis>, D::Error> {
    struct MillisVisitor;

    impl<'de> de::Visitor<'de> for MillisVisitor {
        type Value = Option<Millis>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional i64 or numeric string internalDate")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(Millis(v)))
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            i64::try_from(v).map(|n| Some(Millis(n))).map_err(|_range| {
                E::invalid_value(de::Unexpected::Unsigned(v), &"an i64 internalDate")
            })
        }

        fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
            s.parse::<i64>()
                .map(|n| Some(Millis(n)))
                .map_err(|_parse| E::invalid_value(de::Unexpected::Str(s), &"an i64 internalDate"))
        }
    }

    deserializer.deserialize_option(MillisVisitor)
}
