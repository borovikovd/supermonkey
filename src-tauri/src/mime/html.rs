use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cssparser::{ParseError, Parser, ToCss as _, Token};
use regex::Regex;

use super::outgoing::InlinePart;
use super::parse::{decode_base64_lenient, normalize_cid};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CidImages {
    by_cid: HashMap<String, (String, Vec<u8>)>,
}

impl CidImages {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, cid: &str, mime_type: String, bytes: Vec<u8>) {
        if let Some(norm) = normalize_cid(cid) {
            self.by_cid.insert(norm, (mime_type, bytes));
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_cid.is_empty()
    }

    fn write_data_uri(&self, cid_ref: &str, dst: &mut String) -> bool {
        let Some(raw) = cid_ref
            .strip_prefix("cid:")
            .or_else(|| cid_ref.strip_prefix("CID:"))
        else {
            return false;
        };
        let Some(norm) = normalize_cid(raw) else {
            return false;
        };
        let Some((mime, bytes)) = self.by_cid.get(&norm) else {
            return false;
        };
        let Some(safe_mime) = safe_raster_mime(mime) else {
            return false;
        };
        dst.push_str("data:");
        dst.push_str(safe_mime);
        dst.push_str(";base64,");
        STANDARD.encode_string(bytes, dst);
        true
    }
}

fn safe_raster_mime(mime: &str) -> Option<&'static str> {
    const SAFE: [&str; 5] = [
        "image/png",
        "image/jpeg",
        "image/jpg",
        "image/gif",
        "image/webp",
    ];
    SAFE.into_iter().find(|s| mime.eq_ignore_ascii_case(s))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RawBody {
    pub html: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub html: String,
    pub quote_html: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftBody {
    pub html: String,
    pub quote_html: Option<String>,
}

impl RawBody {
    fn source_html(&self) -> Cow<'_, str> {
        match (&self.html, &self.text) {
            (Some(html), _) if !html.trim().is_empty() => Cow::Borrowed(html.as_str()),
            (_, Some(text)) => Cow::Owned(text_to_html(text)),
            _ => Cow::Borrowed(""),
        }
    }

    #[must_use]
    pub fn render(self, cids: &CidImages, is_forward: bool) -> Body {
        let source_html = self.source_html();
        let (visible_raw, quote_raw) = if is_forward {
            (source_html.as_ref(), None)
        } else {
            split_quoted_history(&source_html)
        };
        let html = sanitize_html(visible_raw, cids);
        let quote_html = quote_raw
            .map(|q| sanitize_html(q, cids))
            .filter(|q| !q.trim().is_empty());
        let text = match self.text {
            Some(t) if !t.trim().is_empty() => t,
            _ => html_to_text(&source_html),
        };
        Body {
            html,
            quote_html,
            text,
        }
    }

    #[must_use]
    pub fn to_draft(&self, cids: &CidImages) -> DraftBody {
        let source_html = self.source_html();
        let (body_raw, quote_raw) = split_gmail_quote(&source_html);
        let html = sanitize_html(body_raw, cids);
        let quote_html = quote_raw
            .map(|q| sanitize_html(q, cids))
            .filter(|q| !q.trim().is_empty());
        DraftBody { html, quote_html }
    }
}

pub(crate) fn collect_cid_refs(html: &str, out: &mut HashSet<String>) {
    static CID_ATTR: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"(?i)\bcid:([^\s"'<>)\]]+)"#).ok());
    let Some(re) = CID_ATTR.as_ref() else {
        return;
    };
    for cap in re.captures_iter(html) {
        if let Some(m) = cap.get(1)
            && let Some(norm) = normalize_cid(m.as_str())
        {
            out.insert(norm);
        }
    }
}

#[must_use]
pub fn sanitize_html(html: &str, cids: &CidImages) -> String {
    static POLICY: LazyLock<ammonia::Builder<'static>> = LazyLock::new(ammonia_builder);
    let cleaned = POLICY.clean(html).to_string();
    let styled = sanitize_style_blocks(&cleaned);
    if cids.is_empty() {
        return match styled {
            Cow::Borrowed(_) => cleaned,
            Cow::Owned(s) => s,
        };
    }
    match replace_cid_attrs(&styled, cids) {
        Cow::Borrowed(_) => match styled {
            Cow::Borrowed(_) => cleaned,
            Cow::Owned(s) => s,
        },
        Cow::Owned(s) => s,
    }
}

struct CidAttrReplacer<'a>(&'a CidImages);

impl regex::Replacer for CidAttrReplacer<'_> {
    fn replace_append(&mut self, caps: &regex::Captures<'_>, dst: &mut String) {
        let prefix = caps.get(1).map_or("", |m| m.as_str());
        let cid_val = caps.get(2).map_or("", |m| m.as_str());
        let suffix = caps.get(3).map_or("", |m| m.as_str());
        dst.push_str(prefix);
        if !self.0.write_data_uri(cid_val, dst) {
            dst.push_str(cid_val);
        }
        dst.push_str(suffix);
    }
}

fn replace_cid_attrs<'a>(html: &'a str, cids: &CidImages) -> Cow<'a, str> {
    static CID_ATTR: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"(?i)(\b(?:src|background)=")(cid:[^"]+)(")"#).ok());
    CID_ATTR.as_ref().map_or(Cow::Borrowed(html), |re| {
        re.replace_all(html, CidAttrReplacer(cids))
    })
}

fn ammonia_builder() -> ammonia::Builder<'static> {
    let mut b = ammonia::Builder::default();
    b.add_tags(["style", "font", "center", "u", "s", "big", "small"]);
    b.rm_clean_content_tags(["style"]);
    b.add_clean_content_tags([
        "title", "iframe", "object", "svg", "math", "noscript", "textarea", "select", "option",
    ]);
    b.add_generic_attributes([
        "id",
        "class",
        "style",
        "align",
        "valign",
        "bgcolor",
        "background",
        "width",
        "height",
        "title",
        "dir",
    ]);
    b.add_tag_attributes("a", ["href", "target", "name"]);
    b.add_tag_attributes("img", ["src", "alt", "border"]);
    b.add_tag_attributes("table", ["cellpadding", "cellspacing", "border"]);
    b.add_tag_attributes("td", ["colspan", "rowspan", "nowrap"]);
    b.add_tag_attributes("th", ["colspan", "rowspan", "nowrap"]);
    b.add_tag_attributes("font", ["face", "color", "size"]);
    b.add_url_schemes(["http", "https", "mailto", "ftp", "cid", "data"]);
    b.link_rel(Some("noopener noreferrer"));
    b.attribute_filter(filter_attribute);
    b
}

fn filter_attribute<'a>(tag: &str, attr: &str, value: &'a str) -> Option<Cow<'a, str>> {
    match attr {
        "style" => Some(sanitize_css(value, true)),
        "src" | "background" => {
            let trimmed = value.trim();
            if trimmed
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("cid:"))
            {
                return Some(Cow::Borrowed(trimmed));
            }
            if trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
            {
                return is_safe_image_data_uri(trimmed).then_some(Cow::Borrowed(trimmed));
            }
            url_scheme_allowed(trimmed, false).then_some(Cow::Borrowed(trimmed))
        }
        "href" => {
            let trimmed = value.trim();
            if trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
            {
                return None;
            }
            (tag == "a" && url_scheme_allowed(trimmed, true)).then_some(Cow::Borrowed(trimmed))
        }
        _ => Some(Cow::Borrowed(value)),
    }
}

fn is_safe_image_data_uri(uri: &str) -> bool {
    const PREFIXES: [&str; 5] = [
        "data:image/png;",
        "data:image/jpeg;",
        "data:image/jpg;",
        "data:image/gif;",
        "data:image/webp;",
    ];
    let trimmed = uri.trim_start();
    PREFIXES.iter().any(|prefix| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

fn url_scheme_allowed(url: &str, allow_ftp: bool) -> bool {
    let mut prefix = [0u8; 8];
    let mut len = 0usize;
    let mut has_colon = false;
    for ch in url
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_whitespace())
    {
        if len == 0 && ch == '#' {
            return true;
        }
        has_colon |= ch == ':';
        if len < prefix.len() {
            prefix[len] = u8::try_from(u32::from(ch))
                .ok()
                .map_or(0, |b| b.to_ascii_lowercase());
            len += 1;
        } else if has_colon {
            break;
        }
    }
    if !has_colon {
        return true;
    }
    let head = &prefix[..len];
    head.starts_with(b"http://")
        || head.starts_with(b"https://")
        || head.starts_with(b"mailto:")
        || (allow_ftp && head.starts_with(b"ftp://"))
}

struct StyleBlockReplacer;

impl regex::Replacer for StyleBlockReplacer {
    fn replace_append(&mut self, caps: &regex::Captures<'_>, dst: &mut String) {
        dst.push_str(caps.get(1).map_or("", |m| m.as_str()));
        let cleaned = sanitize_css(caps.get(2).map_or("", |m| m.as_str()), false);
        if cleaned.contains('<') {
            for ch in cleaned.chars() {
                if ch == '<' {
                    dst.push_str("\\3c ");
                } else {
                    dst.push(ch);
                }
            }
        } else {
            dst.push_str(&cleaned);
        }
        dst.push_str(caps.get(3).map_or("", |m| m.as_str()));
    }
}

fn sanitize_style_blocks(html: &str) -> Cow<'_, str> {
    static STYLE_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?is)(<style\b[^>]*>)(.*?)(</style>)").ok());
    STYLE_RE.as_ref().map_or(Cow::Borrowed(html), |re| {
        re.replace_all(html, StyleBlockReplacer)
    })
}

const MAX_CSS_DEPTH: usize = 64;

fn css_url_allowed(raw: &str) -> bool {
    let trimmed = raw.trim();
    url_scheme_allowed(trimmed, false) || is_safe_image_data_uri(trimmed)
}

fn push_token_css(token: &Token<'_>, out: &mut String) {
    if token.to_css(out).is_err() {}
}

fn skip_nested(parser: &mut Parser<'_>) {
    let _res = parser.parse_nested_block(|p| {
        while p.next_including_whitespace().is_ok() {}
        Ok::<_, ParseError<()>>(())
    });
}

fn skip_at_rule(parser: &mut Parser<'_>) {
    while let Ok(tok) = parser.next_including_whitespace() {
        match tok {
            Token::Semicolon => break,
            Token::CurlyBracketBlock => {
                skip_nested(parser);
                break;
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock | Token::Function(_) => {
                skip_nested(parser);
            }
            Token::Ident(_)
            | Token::AtKeyword(_)
            | Token::Hash(_)
            | Token::IDHash(_)
            | Token::QuotedString(_)
            | Token::UnquotedUrl(_)
            | Token::Delim(_)
            | Token::Number { .. }
            | Token::Percentage { .. }
            | Token::Dimension { .. }
            | Token::WhiteSpace(_)
            | Token::Comment(_)
            | Token::Colon
            | Token::Comma
            | Token::IncludeMatch
            | Token::DashMatch
            | Token::PrefixMatch
            | Token::SuffixMatch
            | Token::SubstringMatch
            | Token::CDO
            | Token::CDC
            | Token::BadUrl(_)
            | Token::BadString(_)
            | Token::CloseParenthesis
            | Token::CloseSquareBracket
            | Token::CloseCurlyBracket => {}
        }
    }
}

fn extract_url_arg(parser: &mut Parser<'_>) -> Option<String> {
    let mut found: Option<String> = None;
    let mut valid = true;
    let _res = parser.parse_nested_block(|p| {
        while let Ok(tok) = p.next_including_whitespace() {
            match tok {
                Token::WhiteSpace(_) => {}
                Token::QuotedString(s) | Token::UnquotedUrl(s) if found.is_none() => {
                    found = Some(s.as_ref().to_owned());
                }
                Token::Ident(_)
                | Token::AtKeyword(_)
                | Token::Hash(_)
                | Token::IDHash(_)
                | Token::QuotedString(_)
                | Token::UnquotedUrl(_)
                | Token::Delim(_)
                | Token::Number { .. }
                | Token::Percentage { .. }
                | Token::Dimension { .. }
                | Token::Comment(_)
                | Token::Colon
                | Token::Semicolon
                | Token::Comma
                | Token::IncludeMatch
                | Token::DashMatch
                | Token::PrefixMatch
                | Token::SuffixMatch
                | Token::SubstringMatch
                | Token::CDO
                | Token::CDC
                | Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock
                | Token::BadUrl(_)
                | Token::BadString(_)
                | Token::CloseParenthesis
                | Token::CloseSquareBracket
                | Token::CloseCurlyBracket => {
                    valid = false;
                }
            }
        }
        Ok::<_, ParseError<()>>(())
    });
    valid.then_some(found).flatten()
}

fn sanitize_css_function(
    token: &Token<'_>,
    name: &str,
    parser: &mut Parser<'_>,
    out: &mut String,
    depth: usize,
) {
    if name.eq_ignore_ascii_case("expression") {
        skip_nested(parser);
        out.push_str("none");
        return;
    }
    if name.eq_ignore_ascii_case("url") || name.eq_ignore_ascii_case("src") {
        match extract_url_arg(parser) {
            Some(url) if css_url_allowed(&url) => {
                push_token_css(token, out);
                push_token_css(&Token::QuotedString(url.into()), out);
                out.push(')');
            }
            _ => out.push_str("none"),
        }
        return;
    }
    if depth >= MAX_CSS_DEPTH {
        skip_nested(parser);
        return;
    }
    let child_image_set =
        name.eq_ignore_ascii_case("image-set") || name.eq_ignore_ascii_case("-webkit-image-set");
    push_token_css(token, out);
    let _res = parser.parse_nested_block(|p| {
        sanitize_css_stream(p, out, depth + 1, child_image_set);
        Ok::<_, ParseError<()>>(())
    });
    out.push(')');
}

fn sanitize_css_block(
    delims: (char, char),
    parser: &mut Parser<'_>,
    out: &mut String,
    depth: usize,
    in_image_set: bool,
) {
    if depth >= MAX_CSS_DEPTH {
        skip_nested(parser);
        return;
    }
    out.push(delims.0);
    let _res = parser.parse_nested_block(|p| {
        sanitize_css_stream(p, out, depth + 1, in_image_set);
        Ok::<_, ParseError<()>>(())
    });
    out.push(delims.1);
}

fn push_checked_url_token(tok: &Token<'_>, raw: &str, out: &mut String) {
    if css_url_allowed(raw) {
        push_token_css(tok, out);
    } else {
        out.push_str("none");
    }
}

fn sanitize_css_stream(
    parser: &mut Parser<'_>,
    out: &mut String,
    depth: usize,
    in_image_set: bool,
) {
    while let Ok(tok) = parser.next_including_whitespace().cloned() {
        match &tok {
            Token::AtKeyword(name) if name.eq_ignore_ascii_case("import") => skip_at_rule(parser),
            Token::Delim('@') => {
                let checkpoint = parser.state();
                if matches!(parser.next(), Ok(Token::Ident(name)) if name.eq_ignore_ascii_case("import"))
                {
                    skip_at_rule(parser);
                } else {
                    parser.reset(&checkpoint);
                    out.push('@');
                }
            }
            Token::UnquotedUrl(raw) => push_checked_url_token(&tok, raw.as_ref(), out),
            Token::BadUrl(_) => out.push_str("none"),
            Token::BadString(_) => {}
            Token::QuotedString(s) if in_image_set => push_checked_url_token(&tok, s.as_ref(), out),
            Token::Function(name) => sanitize_css_function(&tok, name.as_ref(), parser, out, depth),
            Token::ParenthesisBlock => {
                sanitize_css_block(('(', ')'), parser, out, depth, in_image_set);
            }
            Token::SquareBracketBlock => {
                sanitize_css_block(('[', ']'), parser, out, depth, in_image_set);
            }
            Token::CurlyBracketBlock => {
                sanitize_css_block(('{', '}'), parser, out, depth, in_image_set);
            }
            Token::Ident(_)
            | Token::AtKeyword(_)
            | Token::Hash(_)
            | Token::IDHash(_)
            | Token::QuotedString(_)
            | Token::Delim(_)
            | Token::Number { .. }
            | Token::Percentage { .. }
            | Token::Dimension { .. }
            | Token::WhiteSpace(_)
            | Token::Comment(_)
            | Token::Colon
            | Token::Semicolon
            | Token::Comma
            | Token::IncludeMatch
            | Token::DashMatch
            | Token::PrefixMatch
            | Token::SuffixMatch
            | Token::SubstringMatch
            | Token::CDO
            | Token::CDC
            | Token::CloseParenthesis
            | Token::CloseSquareBracket
            | Token::CloseCurlyBracket => push_token_css(&tok, out),
        }
    }
}

fn sanitize_css(css: &str, decode_entities: bool) -> Cow<'_, str> {
    let decoded = if decode_entities {
        html_escape::decode_html_entities(css)
    } else {
        Cow::Borrowed(css)
    };
    let mut parser = Parser::new(&decoded);
    let mut out = String::with_capacity(decoded.len());
    sanitize_css_stream(&mut parser, &mut out, 0, false);
    Cow::Owned(out)
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[must_use]
pub fn html_is_blank(html: &str) -> bool {
    mail_parser::html_to_text(html).trim().is_empty()
}

#[must_use]
pub fn html_to_text(html: &str) -> String {
    collapse_whitespace(&mail_parser::html_to_text(html))
}

#[must_use]
pub fn html_to_plain(html: &str) -> String {
    let text = mail_parser::html_to_text(html);
    let trimmed = text.trim();
    let mut out = String::with_capacity(trimmed.len());
    for (idx, line) in trimmed.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line.trim_end());
    }
    out
}

#[must_use]
pub fn snippet_text(html: &str) -> String {
    let text = mail_parser::html_to_text(html);
    let mut out = String::with_capacity(200.min(text.len()));
    let mut remaining = 200usize;
    for word in text.split_whitespace() {
        if remaining == 0 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
        for ch in word.chars().take(remaining) {
            out.push(ch);
            remaining -= 1;
        }
    }
    out
}

#[must_use]
pub fn text_to_html(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let (body_lines, quote_lines) = match find_plain_quote_start(&lines) {
        Some(idx) => (&lines[..idx], Some(&lines[idx..])),
        None => (lines.as_slice(), None),
    };
    let mut out = String::with_capacity(text.len());
    push_plain_lines(&mut out, body_lines);
    if let Some(q) = quote_lines {
        out.push_str("<div class=\"gmail_quote\">");
        push_plain_lines(&mut out, q);
        out.push_str("</div>");
    }
    out
}

fn find_plain_quote_start(lines: &[&str]) -> Option<usize> {
    let last_non_empty = lines.iter().rposition(|l| !l.trim().is_empty())?;
    if !lines[last_non_empty].trim_start().starts_with('>') {
        return None;
    }
    let mut start = last_non_empty;
    while start > 0 {
        let prev = lines[start - 1].trim();
        if prev.starts_with('>') || prev.is_empty() {
            start -= 1;
        } else {
            break;
        }
    }
    while start < last_non_empty && lines[start].trim().is_empty() {
        start += 1;
    }
    if start > 0 {
        let mut attr = start - 1;
        while attr > 0 && lines[attr].trim().is_empty() {
            attr -= 1;
        }
        let line = lines[attr].trim();
        if line.ends_with("wrote:") || line.starts_with("On ") && line.ends_with(':') {
            start = attr;
        }
    }
    (start > 0).then_some(start)
}

fn push_plain_lines(out: &mut String, lines: &[&str]) {
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push_str("<br>");
        }
        push_linkified(out, line);
    }
}

fn push_linkified(out: &mut String, line: &str) {
    static URL_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s<>"]+"#).ok());
    let Some(re) = URL_RE.as_ref() else {
        html_escape::encode_text_to_string(line, out);
        return;
    };
    let mut last = 0;
    for m in re.find_iter(line) {
        html_escape::encode_text_to_string(&line[last..m.start()], out);
        let url = m.as_str().trim_end_matches(['.', ',', ';', ')', '!', '?']);
        out.push_str("<a href=\"");
        html_escape::encode_double_quoted_attribute_to_string(url, out);
        out.push_str("\">");
        html_escape::encode_text_to_string(url, out);
        out.push_str("</a>");
        html_escape::encode_text_to_string(&m.as_str()[url.len()..], out);
        last = m.end();
    }
    html_escape::encode_text_to_string(&line[last..], out);
}

const GMAIL_QUOTE_PATTERN: &str =
    r#"(?i)<div\b[^>]*class\s*=\s*["'][^"']*\bgmail_quote\b[^"']*["'][^>]*>"#;

#[must_use]
pub fn split_gmail_quote(html: &str) -> (&str, Option<&str>) {
    static GMAIL_QUOTE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(GMAIL_QUOTE_PATTERN).ok());
    match GMAIL_QUOTE.as_ref().and_then(|re| re.find(html)) {
        Some(m) => (&html[..m.start()], Some(&html[m.start()..])),
        None => (html, None),
    }
}

#[must_use]
pub fn split_quoted_history(html: &str) -> (&str, Option<&str>) {
    static QUOTE_MARKERS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"{GMAIL_QUOTE_PATTERN}|(?i)<blockquote\b[^>]*type\s*=\s*["']cite["'][^>]*>|<div\b[^>]*id\s*=\s*["']appendonsend["'][^>]*>"#
        ))
        .ok()
    });
    let Some(m) = QUOTE_MARKERS.as_ref().and_then(|re| re.find(html)) else {
        return (html, None);
    };
    let before = &html[..m.start()];
    if html_is_blank(before) {
        return (html, None);
    }
    if let Some(end) = quoted_block_end(html, m.as_str(), m.end())
        && !html_is_blank(&html[end..])
    {
        return (html, None);
    }
    (before, Some(&html[m.start()..]))
}

fn quoted_block_end(html: &str, open_tag: &str, after_open: usize) -> Option<usize> {
    static BLOCKQUOTE_TAGS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)</?blockquote\b[^>]*>").ok());
    static DIV_TAGS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)</?div\b[^>]*>").ok());
    let lower = open_tag.to_ascii_lowercase();
    let tags = if lower.starts_with("<blockquote") {
        BLOCKQUOTE_TAGS.as_ref()?
    } else if lower.contains("gmail_quote") {
        DIV_TAGS.as_ref()?
    } else {
        return None;
    };
    let rest = html.get(after_open..)?;
    let mut depth = 1usize;
    for tag in tags.find_iter(rest) {
        if tag.as_str().starts_with("</") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(after_open.saturating_add(tag.end()));
            }
        } else {
            depth = depth.saturating_add(1);
        }
    }
    None
}

#[must_use]
pub fn data_images_to_cid<'a>(
    html: &'a str,
    known: &[InlinePart],
) -> (Cow<'a, str>, Vec<InlinePart>) {
    static DATA_IMG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)data:(image/[a-z0-9.+-]+);base64,([A-Za-z0-9+/=\s]+)").ok()
    });
    let Some(re) = DATA_IMG.as_ref() else {
        return (Cow::Borrowed(html), Vec::new());
    };
    let mut added: Vec<InlinePart> = Vec::new();
    let rewritten = re.replace_all(html, |caps: &regex::Captures<'_>| {
        let mime = caps
            .get(1)
            .map_or("image/png", |m| m.as_str())
            .to_ascii_lowercase();
        let bytes = decode_base64_lenient(caps.get(2).map_or("", |m| m.as_str()));
        if let Some(same) = known
            .iter()
            .chain(&added)
            .find(|p| p.data == bytes && p.mime_type == mime)
        {
            return format!("cid:{}", same.content_id);
        }
        let mut n = known.len().saturating_add(added.len()).saturating_add(1);
        let cid = loop {
            let candidate = format!("inline-{n}@supermonkey.local");
            if !known
                .iter()
                .chain(&added)
                .any(|p| p.content_id == candidate)
            {
                break candidate;
            }
            n = n.saturating_add(1);
        };
        let replacement = format!("cid:{cid}");
        added.push(InlinePart {
            content_id: cid,
            mime_type: mime,
            data: bytes,
        });
        replacement
    });
    (rewritten, added)
}
