use serde::{Deserialize, Serialize};

use crate::model::{
    DraftId, GmailDraftId, GmailMessageId, LabelId, MessageChange, Millis, ThreadChange, ThreadId,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModifyOpPayload {
    pub(crate) thread: ThreadId,
    pub(crate) gmail_msg_ids: Vec<GmailMessageId>,
    pub(crate) add: Vec<LabelId>,
    pub(crate) remove: Vec<LabelId>,
    pub(crate) revert: ThreadChange,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct ThreadChangeRef<'a> {
    pub(crate) thread: ThreadId,
    pub(crate) messages: &'a [MessageChange],
    pub(crate) snooze_before: Option<Millis>,
    pub(crate) snooze_after: Option<Millis>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModifyOpPayloadRef<'a> {
    pub(crate) thread: ThreadId,
    pub(crate) gmail_msg_ids: &'a [&'a GmailMessageId],
    pub(crate) add: &'a [LabelId],
    pub(crate) remove: &'a [LabelId],
    pub(crate) revert: ThreadChangeRef<'a>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateLabelOpPayload {
    pub(crate) local_id: LabelId,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateLabelOpPayloadRef<'a> {
    pub(crate) local_id: &'a LabelId,
    pub(crate) name: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftOpPayload {
    pub(crate) draft_id: DraftId,
    pub(crate) gmail_draft_id: Option<GmailDraftId>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftOpPayloadRef<'a> {
    pub(crate) draft_id: &'a DraftId,
    pub(crate) gmail_draft_id: Option<&'a GmailDraftId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrashSentOpPayload {
    pub(crate) gmail_msg_id: GmailMessageId,
}
