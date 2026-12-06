use std::borrow::Cow;
use std::collections::HashSet;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use encoding_rs::Encoding;
use mail_parser::HeaderForm;
use percent_encoding::percent_decode_str;
use serde::Deserialize;

use crate::model::{Addr, DraftId, GmailAttachmentId, Millis};

use super::html::{RawBody, collect_cid_refs};

pub const DRAFT_HEADER: &str = "X-Supermonkey-Draft";

const INDIFFERENT: GeneralPurposeConfig =
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
const URL_SAFE_LENIENT: GeneralPurpose = GeneralPurpose::new(&alphabet::URL_SAFE, INDIFFERENT);
const STANDARD_LENIENT: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, INDIFFERENT);

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WirePart {
    #[serde(default)]
    pub part_id: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub headers: Vec<WireHeader>,
    #[serde(default)]
    pub body: WireBody,
    #[serde(default)]
    pub parts: Vec<Self>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct WireHeader {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireBody {
    #[serde(default)]
    pub attachment_id: Option<GmailAttachmentId>,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MessageHeaders {
    pub from: Vec<Addr>,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    pub subject: String,
    pub date: Option<Millis>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub is_list: bool,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
    pub draft_id: Option<DraftId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub attachment_id: Option<GmailAttachmentId>,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub inline_data: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineFetch<'a> {
    pub content_id: &'a str,
    pub mime_type: &'a str,
    pub attachment_id: Option<&'a GmailAttachmentId>,
    pub inline_data: Option<&'a [u8]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMessage {
    pub headers: MessageHeaders,
    pub raw_body: RawBody,
    pub parts: Vec<Part>,
}

impl ParsedMessage {
    pub fn inline_fetches(&self) -> impl Iterator<Item = InlineFetch<'_>> {
        self.parts.iter().filter_map(|p| {
            let cid = p.content_id.as_deref()?;
            p.is_inline.then_some(InlineFetch {
                content_id: cid,
                mime_type: &p.mime_type,
                attachment_id: p.attachment_id.as_ref(),
                inline_data: p.inline_data.as_deref(),
            })
        })
    }
}

#[must_use]
pub fn parse_message(mut root: WirePart) -> ParsedMessage {
    let headers = extract_headers(&mut root.headers);
    let mut acc = WalkAcc::default();
    walk_part(root, 0, &mut acc);
    finish_walk(headers, acc)
}

#[derive(Default)]
struct WalkAcc {
    plain_parts: Vec<String>,
    html_parts: Vec<String>,
    own_cids: HashSet<String>,
    nested_cids: Vec<HashSet<String>>,
    candidates: Vec<Candidate>,
}

struct Candidate {
    scope: usize,
    part: Part,
}

fn take_part_mime(part: &mut WirePart) -> String {
    if !part.mime_type.is_empty() {
        let trimmed = part.mime_type.trim();
        if trimmed.len() == part.mime_type.len()
            && !trimmed.contains(';')
            && !trimmed.bytes().any(|b| b.is_ascii_uppercase())
        {
            return std::mem::take(&mut part.mime_type);
        }
        return header_kind(&part.mime_type).into_owned();
    }
    find_header(&part.headers, "content-type").map_or_else(
        || "text/plain".to_owned(),
        |ct| header_kind(ct).into_owned(),
    )
}

fn walk_part(mut part: WirePart, scope: usize, acc: &mut WalkAcc) {
    let body_mime = match &*header_kind(if part.mime_type.is_empty() {
        find_header(&part.headers, "content-type").unwrap_or("text/plain")
    } else {
        &part.mime_type
    }) {
        k if k.starts_with("multipart/") => {
            for child in part.parts {
                walk_part(child, scope, acc);
            }
            return;
        }
        "message/rfc822" if !part.parts.is_empty() => {
            let children = std::mem::take(&mut part.parts);
            if part.body.attachment_id.is_some() {
                let filename = resolve_filename(&mut part);
                acc.candidates.push(Candidate {
                    scope,
                    part: build_part(part, "message/rfc822".to_owned(), filename),
                });
            }
            let nested_scope = acc.nested_cids.len() + 1;
            acc.nested_cids.push(HashSet::new());
            for child in children {
                walk_part(child, nested_scope, acc);
            }
            return;
        }
        "text/plain" => Some("text/plain"),
        "text/html" => Some("text/html"),
        _ => None,
    };

    let is_attachment_disp = find_header(&part.headers, "content-disposition")
        .is_some_and(|disp| header_kind(disp) == "attachment");
    let filename = resolve_filename(&mut part);
    let has_att_id = part.body.attachment_id.is_some();

    if !is_attachment_disp
        && filename.is_empty()
        && !has_att_id
        && let Some(mime) = body_mime
        && record_body(&part, mime, scope, acc)
    {
        return;
    }
    if has_att_id
        || !filename.is_empty()
        || is_attachment_disp
        || find_header(&part.headers, "content-id").is_some()
    {
        let mime = body_mime.map_or_else(|| take_part_mime(&mut part), str::to_owned);
        acc.candidates.push(Candidate {
            scope,
            part: build_part(part, mime, filename),
        });
    }
}

fn record_body(part: &WirePart, mime: &str, scope: usize, acc: &mut WalkAcc) -> bool {
    if mime == "text/plain" {
        if scope == 0
            && let Some(text) = decode_part_text(part)
        {
            acc.plain_parts.push(text);
        }
        return true;
    }
    if mime == "text/html" {
        if let Some(html) = decode_part_text(part) {
            if scope == 0 {
                collect_cid_refs(&html, &mut acc.own_cids);
                acc.html_parts.push(html);
            } else if let Some(set) = acc.nested_cids.get_mut(scope - 1) {
                collect_cid_refs(&html, set);
            }
        }
        return true;
    }
    false
}

fn build_part(part: WirePart, mime: String, filename: String) -> Part {
    let content_id = find_header(&part.headers, "content-id").and_then(normalize_cid);
    let inline_data = if part.body.attachment_id.is_none() {
        part.body.data.as_deref().map(decode_base64_lenient)
    } else {
        None
    };
    let size = if part.body.size > 0 {
        part.body.size
    } else {
        inline_data
            .as_ref()
            .map_or(0, |d| i64::try_from(d.len()).unwrap_or(i64::MAX))
    };
    let name = if filename.is_empty() {
        default_filename(&mime, &part.part_id)
    } else {
        filename
    };
    Part {
        id: part.part_id,
        filename: name,
        mime_type: mime,
        size,
        attachment_id: part.body.attachment_id,
        content_id,
        is_inline: false,
        inline_data,
    }
}

fn finish_walk(headers: MessageHeaders, acc: WalkAcc) -> ParsedMessage {
    let mut parts = Vec::with_capacity(acc.candidates.len());
    for mut cand in acc.candidates {
        let is_image = cand.part.mime_type.starts_with("image/");
        let referenced = cand.part.content_id.as_deref().is_some_and(|cid| {
            if cand.scope == 0 {
                acc.own_cids.contains(cid)
            } else {
                acc.nested_cids
                    .get(cand.scope - 1)
                    .is_some_and(|set| set.contains(cid))
            }
        });
        if cand.scope > 0 && is_image && referenced {
            continue;
        }
        if cand.scope == 0 {
            cand.part.is_inline = is_image && referenced;
        }
        parts.push(cand.part);
    }
    let text = join_parts(acc.plain_parts);
    let html = join_parts(acc.html_parts);
    ParsedMessage {
        headers,
        raw_body: RawBody { html, text },
        parts,
    }
}

fn join_parts(mut parts: Vec<String>) -> Option<String> {
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(parts.join("\n")),
    }
}

fn extract_headers(headers: &mut [WireHeader]) -> MessageHeaders {
    let mut out = MessageHeaders::default();
    let mut has_list_hdr = false;
    for h in headers {
        h.name.make_ascii_lowercase();
        match h.name.as_str() {
            "from" => out.from.extend(parse_address_list(&h.value)),
            "to" => out.to.extend(parse_address_list(&h.value)),
            "cc" => out.cc.extend(parse_address_list(&h.value)),
            "bcc" => out.bcc.extend(parse_address_list(&h.value)),
            "reply-to" => out.reply_to.extend(parse_address_list(&h.value)),
            "subject" => {
                out.subject = match decode_encoded_words(&h.value) {
                    Cow::Borrowed(_) => std::mem::take(&mut h.value),
                    Cow::Owned(decoded) => decoded,
                };
            }
            "date" => out.date = parse_date(&h.value),
            "message-id" => out.message_id = bare_id(&h.value),
            "in-reply-to" => out.in_reply_to = bare_id(&h.value),
            "references" => out.references.extend(message_ids(&h.value)),
            "list-id" => has_list_hdr = true,
            "list-unsubscribe" => {
                has_list_hdr = true;
                out.list_unsubscribe = Some(std::mem::take(&mut h.value));
            }
            "list-unsubscribe-post" => {
                out.list_unsubscribe_post = Some(std::mem::take(&mut h.value));
            }
            "precedence" => {
                let v = h.value.trim();
                if v.eq_ignore_ascii_case("bulk") || v.eq_ignore_ascii_case("list") {
                    has_list_hdr = true;
                }
            }
            name if name.eq_ignore_ascii_case(DRAFT_HEADER) => {
                let trimmed = h.value.trim();
                out.draft_id = is_draft_token(trimmed).then(|| DraftId(trimmed.to_owned()));
            }
            _ => {}
        }
    }
    out.is_list = has_list_hdr;
    out
}

pub(crate) fn find_header<'a>(headers: &'a [WireHeader], target: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(target))
        .map(|h| h.value.as_str())
}

fn resolve_filename(part: &mut WirePart) -> String {
    let trimmed = part.filename.trim();
    if !trimmed.is_empty() {
        return match decode_encoded_words(trimmed) {
            Cow::Borrowed(_) if trimmed.len() == part.filename.len() => {
                std::mem::take(&mut part.filename)
            }
            Cow::Borrowed(s) => s.to_owned(),
            Cow::Owned(decoded) => decoded,
        };
    }
    if let Some(disp) = find_header(&part.headers, "content-disposition")
        && let Some(name) = header_param(disp, "filename")
    {
        return name;
    }
    if let Some(ct) = find_header(&part.headers, "content-type")
        && let Some(name) = header_param(ct, "name")
    {
        return name;
    }
    String::new()
}

fn default_filename(mime: &str, part_id: &str) -> String {
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "message/rfc822" => "eml",
        _ => "bin",
    };
    let suffix = if part_id.is_empty() { "file" } else { part_id };
    format!("attachment-{suffix}.{ext}")
}

fn decode_part_text(part: &WirePart) -> Option<String> {
    let raw = part.body.data.as_deref()?;
    let bytes = decode_base64_lenient(raw);
    let charset =
        find_header(&part.headers, "content-type").and_then(|ct| header_param(ct, "charset"));
    Some(decode_text_bytes(bytes, charset.as_deref()))
}

fn decode_text_bytes(bytes: Vec<u8>, charset: Option<&str>) -> String {
    let is_ascii = bytes.is_ascii();
    let bytes = if is_ascii {
        bytes
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => return text,
            Err(err) => err.into_bytes(),
        }
    };
    if let Some(label) = charset
        && let Some(enc) = Encoding::for_label(label.trim().as_bytes())
    {
        if is_ascii && enc.is_ascii_compatible() {
            return String::from_utf8(bytes).unwrap_or_default();
        }
        return enc.decode(&bytes).0.into_owned();
    }
    if is_ascii {
        String::from_utf8(bytes).unwrap_or_default()
    } else {
        encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned()
    }
}

#[must_use]
pub fn decode_base64_lenient(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let cleaned: Cow<'_, [u8]> = if bytes.iter().any(u8::is_ascii_whitespace) {
        let mut buf = Vec::with_capacity(bytes.len());
        buf.extend(bytes.iter().copied().filter(|b| !b.is_ascii_whitespace()));
        Cow::Owned(buf)
    } else {
        Cow::Borrowed(bytes)
    };
    let engine = if cleaned.iter().any(|&b| b == b'+' || b == b'/') {
        &STANDARD_LENIENT
    } else {
        &URL_SAFE_LENIENT
    };
    engine.decode(&*cleaned).unwrap_or_default()
}

pub(crate) fn header_kind(value: &str) -> Cow<'_, str> {
    let base = value.split(';').next().unwrap_or("").trim();
    if base.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(base.to_ascii_lowercase())
    } else {
        Cow::Borrowed(base)
    }
}

pub(crate) fn header_param(header: &str, want: &str) -> Option<String> {
    let parsed = HeaderForm::ContentType.parse(header.as_bytes());
    parsed
        .value()
        .as_content_type()?
        .attribute(want)
        .map(str::to_owned)
}

pub(crate) fn normalize_cid(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('<').trim_end_matches('>');
    let decoded = percent_decode_str(trimmed).decode_utf8_lossy();
    let clean = decoded.trim().to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

#[must_use]
pub fn decode_encoded_words(input: &str) -> Cow<'_, str> {
    if !input.contains("=?") {
        return Cow::Borrowed(input);
    }
    let parsed = HeaderForm::Text.parse(input.as_bytes());
    match parsed.value().as_text() {
        Some(text) if text != input => Cow::Owned(text.to_owned()),
        _ => Cow::Borrowed(input),
    }
}

#[must_use]
pub fn parse_address_list(raw: &str) -> Vec<Addr> {
    let parsed = HeaderForm::Addresses.parse(raw.as_bytes());
    let Some(list) = parsed.value().as_address() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pending_prefix: Option<String> = None;
    for mb in list.mailboxes() {
        let name = mb.name().map(str::trim).filter(|n| !n.is_empty());
        if let Some(email) = mb.address().map(str::trim).filter(|e| e.contains('@')) {
            let full_name = match (pending_prefix.take(), name) {
                (Some(p), Some(n)) => Some(format!("{p}, {n}")),
                (Some(p), None) => Some(p),
                (None, Some(n)) => Some(n.to_owned()),
                (None, None) => None,
            };
            out.push(Addr {
                name: full_name,
                email: email.to_owned(),
            });
        } else if let Some(prefix) = name {
            pending_prefix = Some(match pending_prefix {
                Some(prev) => format!("{prev}, {prefix}"),
                None => prefix.to_owned(),
            });
        } else {
            pending_prefix = None;
        }
    }
    out
}

#[must_use]
pub fn is_valid_email(email: &str) -> bool {
    if email.is_empty() || email.len() > 254 {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !domain.contains('@') && valid_local(local) && valid_domain(domain)
}

fn valid_local(local: &str) -> bool {
    if local.is_empty() || local.len() > 64 || local.starts_with('.') || local.ends_with('.') {
        return false;
    }
    let mut prev_dot = false;
    for b in local.bytes() {
        let ok = b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b);
        if !ok || (b == b'.' && prev_dot) {
            return false;
        }
        prev_dot = b == b'.';
    }
    true
}

fn valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.starts_with('.') || domain.ends_with('.') {
        return false;
    }
    let mut count = 0usize;
    let mut last = "";
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '-' || (!c.is_ascii() && c.is_alphanumeric())
        }) {
            return false;
        }
        count += 1;
        last = label;
    }
    count >= 2 && last.chars().count() >= 2 && !last.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn bare_id(raw: &str) -> Option<String> {
    message_ids(raw).into_iter().next()
}

pub(crate) fn message_ids(raw: &str) -> Vec<String> {
    let parsed = HeaderForm::MessageIds.parse(raw.as_bytes());
    let mut out: Vec<String> = parsed
        .value()
        .as_text_list()
        .map(|list| {
            list.iter()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(|id| format!("<{}>", id.trim_matches(|c| c == '<' || c == '>')))
                .collect()
        })
        .unwrap_or_default();
    if out.is_empty() {
        for tok in raw.split_whitespace() {
            if tok.contains('@') {
                out.push(format!("<{}>", tok.trim_matches(|c| c == '<' || c == '>')));
            }
        }
    }
    out
}

pub(crate) fn is_message_id(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && !s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        && s.starts_with('<')
        && s.ends_with('>')
        && s.len() >= 3
        && !s[1..s.len() - 1].chars().any(char::is_whitespace)
}

pub(crate) fn is_draft_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_date(raw: &str) -> Option<Millis> {
    let parsed = HeaderForm::Date.parse(raw.as_bytes());
    parsed
        .value()
        .as_datetime()
        .map(|dt| Millis(dt.to_timestamp().saturating_mul(1000)))
}
