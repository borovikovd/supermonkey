use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use url::{Host, Url};

use crate::mime::{WireBody, decode_base64_lenient};
use crate::model::{
    FilterId, GmailAttachmentId, GmailDraftId, GmailMessageId, GmailThreadId, HistoryId, LabelId,
    PageToken, SystemLabel,
};

use super::http::{GmailError, HttpClient, LISTS_TIMEOUT, Outcome, ReadResponse};
use super::oauth::Tokens;
use super::quota::{
    AccountScheduler, COST_ATTACHMENT, COST_BATCH_MODIFY, COST_DRAFT_CREATE, COST_DRAFT_DELETE,
    COST_DRAFT_UPDATE, COST_DRAFTS_LIST, COST_FILTER_WRITE, COST_FILTERS_LIST, COST_HISTORY,
    COST_LABEL_CREATE, COST_LABELS_LIST, COST_PROFILE, COST_SEND, COST_SEND_AS, COST_THREADS_LIST,
    COST_TRASH, Priority, Units, cost_message_get, cost_thread_get,
};
use super::wire::{
    Draft, DraftPage, Filter, FilterList, Format, HistoryPage, Label, LabelList, Message, Profile,
    SendAs, SendAsList, Thread, ThreadPage, ThreadQuery,
};

pub const GMAIL_BASE_URL: &str = "https://gmail.googleapis.com";

#[derive(Debug, Error)]
#[error("invalid Gmail base URL {url:?}")]
pub struct InvalidBaseUrl {
    pub url: String,
}

#[derive(Debug)]
pub struct Gmail {
    http: HttpClient,
    base_url: Url,
    tokens: Tokens,
    scheduler: Arc<AccountScheduler>,
}

struct Req<'a> {
    method: Method,
    segments: &'a [&'a str],
    query: &'a [(&'a str, &'a str)],
    priority: Priority,
    cost: Units,
}

impl Gmail {
    pub fn new(
        http: HttpClient,
        base_url: &str,
        tokens: Tokens,
        scheduler: Arc<AccountScheduler>,
    ) -> Result<Self, InvalidBaseUrl> {
        let mut parsed = Url::parse(base_url).map_err(|_parse| InvalidBaseUrl {
            url: base_url.to_owned(),
        })?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
            return Err(InvalidBaseUrl {
                url: base_url.to_owned(),
            });
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        Ok(Self {
            http,
            base_url: parsed,
            tokens,
            scheduler,
        })
    }

    pub async fn get_profile(&self, p: Priority) -> Result<Profile, GmailError> {
        self.get(&["profile"], &[], p, COST_PROFILE).await
    }

    pub async fn list_send_as(&self, p: Priority) -> Result<Vec<SendAs>, GmailError> {
        let list: SendAsList = self
            .get(&["settings", "sendAs"], &[], p, COST_SEND_AS)
            .await?;
        Ok(list.send_as)
    }

    pub async fn list_labels(&self, p: Priority) -> Result<Vec<Label>, GmailError> {
        let list: LabelList = self.get(&["labels"], &[], p, COST_LABELS_LIST).await?;
        Ok(list.labels)
    }

    pub async fn create_label(&self, name: &str, p: Priority) -> Result<Label, GmailError> {
        let body = CreateLabelRef {
            name,
            label_list_visibility: "labelShow",
            message_list_visibility: "show",
        };
        self.post_json(&["labels"], &body, p, COST_LABEL_CREATE)
            .await
    }

    pub async fn list_filters(&self, p: Priority) -> Result<Vec<Filter>, GmailError> {
        let list: FilterList = self
            .get(&["settings", "filters"], &[], p, COST_FILTERS_LIST)
            .await?;
        Ok(list.filter)
    }

    pub async fn create_trash_filter(&self, from: &str, p: Priority) -> Result<Filter, GmailError> {
        let body = CreateTrashFilterRef {
            criteria: FilterCriteriaRef { from },
            action: FilterActionRef {
                add_label_ids: [SystemLabel::Trash.id()],
                remove_label_ids: [SystemLabel::Inbox.id()],
            },
        };
        self.post_json(&["settings", "filters"], &body, p, COST_FILTER_WRITE)
            .await
    }

    pub async fn delete_filter(&self, id: &FilterId, p: Priority) -> Result<(), GmailError> {
        self.delete(&["settings", "filters", id.as_str()], p, COST_FILTER_WRITE)
            .await
    }

    pub async fn list_history(
        &self,
        start_history_id: HistoryId,
        page_token: Option<&PageToken>,
        p: Priority,
    ) -> Result<HistoryPage, GmailError> {
        let start = start_history_id.to_string();
        let mut query = vec![("startHistoryId", start.as_str()), ("maxResults", "500")];
        if let Some(tok) = page_token {
            query.push(("pageToken", tok.as_str()));
        }
        self.get(&["history"], &query, p, COST_HISTORY).await
    }

    pub async fn list_threads(
        &self,
        q: ThreadQuery<'_>,
        p: Priority,
    ) -> Result<ThreadPage, GmailError> {
        let max_str = q.max_results.map(|m| m.to_string());
        let mut query: Vec<(&str, &str)> = Vec::with_capacity(5);
        if let Some(text) = q.q
            && !text.is_empty()
        {
            query.push(("q", text));
        }
        if let Some(label) = q.label_id {
            query.push(("labelIds", label.as_str()));
        }
        if q.include_spam_trash {
            query.push(("includeSpamTrash", "true"));
        }
        if let Some(max) = max_str.as_deref() {
            query.push(("maxResults", max));
        }
        if let Some(tok) = q.page_token {
            query.push(("pageToken", tok.as_str()));
        }
        self.get(&["threads"], &query, p, COST_THREADS_LIST).await
    }

    pub async fn get_thread(
        &self,
        id: &GmailThreadId,
        format: Format,
        p: Priority,
    ) -> Result<Thread, GmailError> {
        self.get(
            &["threads", id.as_str()],
            &[("format", format.as_str())],
            p,
            cost_thread_get(format),
        )
        .await
    }

    pub async fn get_message(
        &self,
        id: &GmailMessageId,
        format: Format,
        p: Priority,
    ) -> Result<Message, GmailError> {
        self.get(
            &["messages", id.as_str()],
            &[("format", format.as_str())],
            p,
            cost_message_get(format),
        )
        .await
    }

    pub async fn get_message_headers(
        &self,
        id: &GmailMessageId,
        headers: &[&str],
        p: Priority,
    ) -> Result<Message, GmailError> {
        let mut query = vec![("format", "metadata")];
        query.extend(headers.iter().map(|h| ("metadataHeaders", *h)));
        self.get(
            &["messages", id.as_str()],
            &query,
            p,
            cost_message_get(Format::Metadata),
        )
        .await
    }

    pub async fn batch_modify(
        &self,
        ids: &[&GmailMessageId],
        add: &[LabelId],
        remove: &[LabelId],
        p: Priority,
    ) -> Result<(), GmailError> {
        let payload = BatchModifyRef {
            ids,
            add_label_ids: add,
            remove_label_ids: remove,
        };
        self.send_empty(
            &Req {
                method: Method::POST,
                segments: &["messages", "batchModify"],
                query: &[],
                priority: p,
                cost: COST_BATCH_MODIFY,
            },
            Some(&payload),
        )
        .await
    }

    pub async fn trash_message(
        &self,
        id: &GmailMessageId,
        p: Priority,
    ) -> Result<Message, GmailError> {
        self.json(
            &Req {
                method: Method::POST,
                segments: &["messages", id.as_str(), "trash"],
                query: &[],
                priority: p,
                cost: COST_TRASH,
            },
            None::<&()>,
        )
        .await
    }

    pub async fn send_message(
        &self,
        raw: &[u8],
        thread_id: Option<&GmailThreadId>,
        p: Priority,
    ) -> Result<Message, GmailError> {
        self.json_raw(
            &Req {
                method: Method::POST,
                segments: &["messages", "send"],
                query: &[],
                priority: p,
                cost: COST_SEND,
            },
            raw,
            RawEnvelope::Message { thread_id },
        )
        .await
    }

    pub async fn get_attachment(
        &self,
        message_id: &GmailMessageId,
        attachment_id: &GmailAttachmentId,
        p: Priority,
    ) -> Result<Vec<u8>, GmailError> {
        let part: WireBody = self
            .get(
                &[
                    "messages",
                    message_id.as_str(),
                    "attachments",
                    attachment_id.as_str(),
                ],
                &[],
                p,
                COST_ATTACHMENT,
            )
            .await?;
        Ok(part.data.as_deref().map_or_default(decode_base64_lenient))
    }

    pub async fn list_drafts(
        &self,
        page_token: Option<&PageToken>,
        p: Priority,
    ) -> Result<DraftPage, GmailError> {
        let mut query = vec![("maxResults", "500")];
        if let Some(tok) = page_token {
            query.push(("pageToken", tok.as_str()));
        }
        self.get(&["drafts"], &query, p, COST_DRAFTS_LIST).await
    }

    pub async fn get_draft(
        &self,
        id: &GmailDraftId,
        format: Format,
        p: Priority,
    ) -> Result<Draft, GmailError> {
        self.get(
            &["drafts", id.as_str()],
            &[("format", format.as_str())],
            p,
            cost_message_get(format),
        )
        .await
    }

    pub async fn create_draft(
        &self,
        raw: &[u8],
        thread_id: Option<&GmailThreadId>,
        p: Priority,
    ) -> Result<Draft, GmailError> {
        self.json_raw(
            &Req {
                method: Method::POST,
                segments: &["drafts"],
                query: &[],
                priority: p,
                cost: COST_DRAFT_CREATE,
            },
            raw,
            RawEnvelope::CreateDraft { thread_id },
        )
        .await
    }

    pub async fn update_draft(
        &self,
        id: &GmailDraftId,
        raw: &[u8],
        thread_id: Option<&GmailThreadId>,
        p: Priority,
    ) -> Result<Draft, GmailError> {
        self.json_raw(
            &Req {
                method: Method::PUT,
                segments: &["drafts", id.as_str()],
                query: &[],
                priority: p,
                cost: COST_DRAFT_UPDATE,
            },
            raw,
            RawEnvelope::UpdateDraft { id, thread_id },
        )
        .await
    }

    pub async fn send_draft(&self, id: &GmailDraftId, p: Priority) -> Result<Message, GmailError> {
        let body = SendDraftRef { id };
        self.post_json(&["drafts", "send"], &body, p, COST_SEND)
            .await
    }

    pub async fn delete_draft(&self, id: &GmailDraftId, p: Priority) -> Result<(), GmailError> {
        self.delete(&["drafts", id.as_str()], p, COST_DRAFT_DELETE)
            .await
    }

    async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        priority: Priority,
        cost: Units,
    ) -> Result<T, GmailError> {
        self.json(
            &Req {
                method: Method::GET,
                segments,
                query,
                priority,
                cost,
            },
            None::<&()>,
        )
        .await
    }

    async fn post_json<T: DeserializeOwned, B: Serialize + Sync>(
        &self,
        segments: &[&str],
        body: &B,
        priority: Priority,
        cost: Units,
    ) -> Result<T, GmailError> {
        self.json(
            &Req {
                method: Method::POST,
                segments,
                query: &[],
                priority,
                cost,
            },
            Some(body),
        )
        .await
    }

    async fn delete(
        &self,
        segments: &[&str],
        priority: Priority,
        cost: Units,
    ) -> Result<(), GmailError> {
        self.send_empty(
            &Req {
                method: Method::DELETE,
                segments,
                query: &[],
                priority,
                cost,
            },
            None::<&()>,
        )
        .await
    }

    async fn json<T: DeserializeOwned, B: Serialize + Sync>(
        &self,
        req: &Req<'_>,
        body: Option<&B>,
    ) -> Result<T, GmailError> {
        let resp = self.send(req, body).await?;
        serde_json::from_slice(&resp.body)
            .map_err(|e| GmailError::new(Outcome::NoResponse, format!("bad Gmail JSON: {e}")))
    }

    async fn json_raw<T: DeserializeOwned>(
        &self,
        req: &Req<'_>,
        raw: &[u8],
        envelope: RawEnvelope<'_>,
    ) -> Result<T, GmailError> {
        let resp = self
            .send_bytes(req, || encode_raw_json(raw, envelope).map(Some))
            .await?;
        serde_json::from_slice(&resp.body)
            .map_err(|e| GmailError::new(Outcome::NoResponse, format!("bad Gmail JSON: {e}")))
    }

    async fn send_empty<B: Serialize + Sync>(
        &self,
        req: &Req<'_>,
        body: Option<&B>,
    ) -> Result<(), GmailError> {
        let _ = self.send(req, body).await?;
        Ok(())
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, GmailError> {
        let mut url = self.base_url.clone();
        {
            let Ok(mut path) = url.path_segments_mut() else {
                return Err(GmailError::new(
                    Outcome::InvalidRequest("base URL can't take path segments".to_owned()),
                    "invalid Gmail base URL",
                ));
            };
            path.pop_if_empty();
            for fixed in ["gmail", "v1", "users", "me"] {
                path.push(fixed);
            }
            for seg in segments {
                path.push(seg);
            }
        }
        Ok(url)
    }

    async fn send<B: Serialize + Sync>(
        &self,
        req: &Req<'_>,
        body: Option<&B>,
    ) -> Result<ReadResponse, GmailError> {
        self.send_bytes(req, || encode_body(body)).await
    }

    async fn send_bytes<F>(
        &self,
        req: &Req<'_>,
        mut build_body: F,
    ) -> Result<ReadResponse, GmailError>
    where
        F: FnMut() -> Result<Option<Vec<u8>>, GmailError>,
    {
        let url = self.endpoint(req.segments)?;
        let token = self.tokens.access_token().await.map_err(not_sent)?;
        let encoded = build_body()?;

        let permit = self.scheduler.acquire(req.priority, req.cost).await;
        let first = self
            .dispatch_once(req, url, encoded, token.expose())
            .await?;
        drop(permit);

        if first.status.as_u16() == 401 {
            let refreshed = self
                .tokens
                .refresh_after_401(token.expose())
                .await
                .map_err(not_sent)?;
            let retry_url = self.endpoint(req.segments)?;
            let retry_encoded = build_body()?;
            let _retry_permit = self.scheduler.acquire(req.priority, req.cost).await;
            let second = self
                .dispatch_once(req, retry_url, retry_encoded, refreshed.expose())
                .await?;
            return if second.status.is_success() {
                Ok(second)
            } else {
                Err(second.to_error())
            };
        }
        if first.status.is_success() {
            Ok(first)
        } else {
            Err(first.to_error())
        }
    }

    async fn dispatch_once(
        &self,
        req: &Req<'_>,
        url: Url,
        body: Option<Vec<u8>>,
        token: &str,
    ) -> Result<ReadResponse, GmailError> {
        let mut builder = self
            .http
            .google_json(req.method.clone(), url, body)
            .bearer_auth(token);
        if !req.query.is_empty() {
            builder = builder.query(req.query);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| GmailError::from_transport(&e))?;
        ReadResponse::read(response).await
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateLabelRef<'a> {
    name: &'a str,
    label_list_visibility: &'static str,
    message_list_visibility: &'static str,
}

#[derive(Serialize)]
struct FilterCriteriaRef<'a> {
    from: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FilterActionRef {
    add_label_ids: [&'static str; 1],
    remove_label_ids: [&'static str; 1],
}

#[derive(Serialize)]
struct CreateTrashFilterRef<'a> {
    criteria: FilterCriteriaRef<'a>,
    action: FilterActionRef,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchModifyRef<'a> {
    ids: &'a [&'a GmailMessageId],
    add_label_ids: &'a [LabelId],
    remove_label_ids: &'a [LabelId],
}

#[derive(Clone, Copy)]
enum RawEnvelope<'a> {
    Message {
        thread_id: Option<&'a GmailThreadId>,
    },
    CreateDraft {
        thread_id: Option<&'a GmailThreadId>,
    },
    UpdateDraft {
        id: &'a GmailDraftId,
        thread_id: Option<&'a GmailThreadId>,
    },
}

#[derive(Serialize)]
struct SendDraftRef<'a> {
    id: &'a GmailDraftId,
}

// URL-safe base64 emits only `[A-Za-z0-9_-]`, so writing it directly into the
// JSON envelope avoids a duplicate buffer and a byte-by-byte JSON escape scan
// over multi-megabyte attachments.
fn encode_raw_json(raw: &[u8], envelope: RawEnvelope<'_>) -> Result<Vec<u8>, GmailError> {
    let encoded_len = base64::encoded_len(raw.len(), false).unwrap_or(raw.len());
    let mut out = String::with_capacity(encoded_len.saturating_add(128));
    let thread_id = match envelope {
        RawEnvelope::Message { thread_id } => {
            out.push_str(r#"{"raw":""#);
            thread_id
        }
        RawEnvelope::CreateDraft { thread_id } => {
            out.push_str(r#"{"message":{"raw":""#);
            thread_id
        }
        RawEnvelope::UpdateDraft { id, thread_id } => {
            let quoted_id = serde_json::to_string(id).map_err(|e| {
                GmailError::new(Outcome::InvalidRequest(e.to_string()), e.to_string())
            })?;
            out.push_str(r#"{"id":"#);
            out.push_str(&quoted_id);
            out.push_str(r#","message":{"raw":""#);
            thread_id
        }
    };
    URL_SAFE_NO_PAD.encode_string(raw, &mut out);
    out.push('"');
    if let Some(tid) = thread_id {
        let quoted_tid = serde_json::to_string(tid)
            .map_err(|e| GmailError::new(Outcome::InvalidRequest(e.to_string()), e.to_string()))?;
        out.push_str(r#","threadId":"#);
        out.push_str(&quoted_tid);
    }
    match envelope {
        RawEnvelope::Message { .. } => out.push('}'),
        RawEnvelope::CreateDraft { .. } | RawEnvelope::UpdateDraft { .. } => out.push_str("}}"),
    }
    Ok(out.into_bytes())
}

fn encode_body<B: Serialize>(body: Option<&B>) -> Result<Option<Vec<u8>>, GmailError> {
    body.map(serde_json::to_vec)
        .transpose()
        .map_err(|e| GmailError::new(Outcome::InvalidRequest(e.to_string()), e.to_string()))
}

fn not_sent(err: GmailError) -> GmailError {
    if matches!(
        err.outcome,
        Outcome::NoResponse | Outcome::ServerError { .. }
    ) {
        GmailError::new(Outcome::Offline, err.detail)
    } else {
        err
    }
}

pub async fn one_click_unsubscribe(http: &HttpClient, raw_url: &str) -> Result<(), GmailError> {
    let parsed = Url::parse(raw_url).map_err(|_parse| {
        GmailError::new(
            Outcome::InvalidRequest("invalid unsubscribe URL".to_owned()),
            "invalid unsubscribe URL",
        )
    })?;
    if !may_post_unsubscribe(&parsed) {
        return Err(GmailError::new(
            Outcome::InvalidRequest("refused unsafe unsubscribe URL".to_owned()),
            "unsubscribe link must use HTTPS",
        ));
    }

    let pinned = if cfg!(debug_assertions) {
        None
    } else {
        let host = parsed.host_str().ok_or_else(|| {
            GmailError::new(
                Outcome::InvalidRequest("missing unsubscribe host".to_owned()),
                "unsubscribe link has no host",
            )
        })?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let resolved: Vec<SocketAddr> =
            tokio::time::timeout(LISTS_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_elapsed| {
                    GmailError::new(Outcome::NoResponse, "unsubscribe host lookup timed out")
                })?
                .map_err(|err| GmailError::new(Outcome::NoResponse, err.to_string()))?
                .collect();
        validate_resolved_addrs(&resolved, false)?;
        let client = HttpClient::pinned_lists_client(host, &resolved)
            .map_err(|err| GmailError::from_transport(&err))?;
        Some(client)
    };

    let client = pinned.as_ref().unwrap_or_else(|| http.lists());
    let response = client
        .post(parsed)
        .header("content-type", "application/x-www-form-urlencoded")
        .body("List-Unsubscribe=One-Click")
        .send()
        .await
        .map_err(|e| GmailError::from_transport(&e))?;
    let status = response.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(GmailError::new(
            Outcome::Rejected {
                status: status.as_u16(),
                reason: None,
            },
            format!("unsubscribe endpoint returned HTTP {}", status.as_u16()),
        ))
    }
}

fn validate_resolved_addrs(addrs: &[SocketAddr], allow_local: bool) -> Result<(), GmailError> {
    if addrs.is_empty() {
        return Err(GmailError::new(
            Outcome::NoResponse,
            "unsubscribe host resolved to no addresses",
        ));
    }
    if !allow_local && addrs.iter().any(|addr| is_private_ip(addr.ip())) {
        return Err(GmailError::new(
            Outcome::InvalidRequest("refused private unsubscribe address".to_owned()),
            "unsubscribe link resolved to a private or loopback address",
        ));
    }
    Ok(())
}

fn may_post_unsubscribe(url: &Url) -> bool {
    let is_local = is_loopback_or_private(url);
    match url.scheme() {
        "https" => cfg!(debug_assertions) || !is_local,
        "http" => cfg!(debug_assertions) && is_local,
        _ => false,
    }
}

fn is_loopback_or_private(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(host)) => {
            host.eq_ignore_ascii_case("localhost")
                || host.rsplit('.').next().is_some_and(|tld| {
                    tld.eq_ignore_ascii_case("localhost") || tld.eq_ignore_ascii_case("local")
                })
        }
        Some(Host::Ipv4(ip)) => is_private_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_private_ip(IpAddr::V6(ip)),
        None => true,
    }
}

const fn is_private_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    octets[0] == 0
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
}

const fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    #[test]
    fn private_ip_blocks_ipv4_mapped_ipv6_cgnat_and_special_ranges() {
        let mapped_loopback: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
        let mapped_private: Ipv6Addr = "::ffff:10.0.0.1".parse().unwrap();
        let mapped_public: Ipv6Addr = "::ffff:93.184.216.34".parse().unwrap();
        assert!(is_private_ip(IpAddr::V6(mapped_loopback)));
        assert!(is_private_ip(IpAddr::V6(mapped_private)));
        assert!(!is_private_ip(IpAddr::V6(mapped_public)));
        assert!(is_private_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
        assert!(is_private_ip(IpAddr::V4(Ipv4Addr::new(100, 127, 255, 254))));
        assert!(!is_private_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))));
        assert!(is_private_ip(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 1))));
        assert!(is_private_ip(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))));
    }

    #[test]
    fn validate_resolved_addrs_blocks_private_loopback_and_mixed_records() {
        let public = SocketAddr::from((Ipv4Addr::new(93, 184, 216, 34), 443));
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 443));
        let metadata = SocketAddr::from((Ipv4Addr::new(169, 254, 169, 254), 443));
        let v6_mapped = SocketAddr::from(("::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap(), 443));

        assert!(validate_resolved_addrs(&[public], false).is_ok());
        assert!(validate_resolved_addrs(&[], false).is_err());
        assert!(validate_resolved_addrs(&[loopback], false).is_err());
        assert!(validate_resolved_addrs(&[metadata], false).is_err());
        assert!(validate_resolved_addrs(&[v6_mapped], false).is_err());
        assert!(
            validate_resolved_addrs(&[public, loopback], false).is_err(),
            "mixed public and private DNS records must be rejected"
        );
    }

    #[test]
    fn encode_raw_json_matches_expected_envelopes_and_escapes_ids() {
        let raw = [0xfb_u8, 0xff, 0xfe, 0x00, 0x01];
        let expected_b64 = URL_SAFE_NO_PAD.encode(raw);
        let tid = GmailThreadId(r#"th"1\2"#.to_owned());
        let did = GmailDraftId(r#"dr"a\b"#.to_owned());

        let msg_plain: serde_json::Value = serde_json::from_slice(
            &encode_raw_json(&raw, RawEnvelope::Message { thread_id: None }).unwrap(),
        )
        .unwrap();
        assert_eq!(msg_plain, serde_json::json!({ "raw": expected_b64 }));

        let msg_thread: serde_json::Value = serde_json::from_slice(
            &encode_raw_json(
                &raw,
                RawEnvelope::Message {
                    thread_id: Some(&tid),
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            msg_thread,
            serde_json::json!({ "raw": expected_b64, "threadId": r#"th"1\2"# })
        );

        let create: serde_json::Value = serde_json::from_slice(
            &encode_raw_json(&raw, RawEnvelope::CreateDraft { thread_id: None }).unwrap(),
        )
        .unwrap();
        assert_eq!(
            create,
            serde_json::json!({ "message": { "raw": expected_b64 } })
        );

        let update: serde_json::Value = serde_json::from_slice(
            &encode_raw_json(
                &raw,
                RawEnvelope::UpdateDraft {
                    id: &did,
                    thread_id: Some(&tid),
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            update,
            serde_json::json!({
                "id": r#"dr"a\b"#,
                "message": { "raw": expected_b64, "threadId": r#"th"1\2"# }
            })
        );
    }
}
