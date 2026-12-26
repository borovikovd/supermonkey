use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use supermonkey_lib::mime::{
    CidImages, WireBody, WireHeader, WirePart, data_images_to_cid, decode_encoded_words,
    html_to_text, is_valid_email, list_unsubscribe, parse_address_list, parse_message,
    sanitize_html, split_quoted_history, text_to_html,
};
use supermonkey_lib::model::GmailAttachmentId;

#[derive(Deserialize)]
struct AddrCase {
    address: String,
    valid: bool,
    why: String,
}

#[test]
fn is_valid_email_matches_shared_fixture_table() {
    let raw = include_str!("fixtures/email-addresses.json");
    let cases: Vec<AddrCase> = serde_json::from_str(raw).unwrap();
    assert!(!cases.is_empty(), "fixture has address cases");
    for c in cases {
        assert_eq!(
            is_valid_email(&c.address),
            c.valid,
            "{}: {}",
            c.address,
            c.why
        );
    }
}

const FORBIDDEN_VECTORS: &[&str] = &[
    "SCRIPT_IN_HEAD",
    "SCRIPT_IN_BODY",
    "SVG_SCRIPT",
    "ONLOAD",
    "ONCLICK",
    "ONERROR",
    "OVER",
    "JS_HREF",
    "JS_HREF_MIXED",
    "data:text/html",
    "FORM_INPUT",
    "FORM_TEXTAREA",
    "IFRAME_FALLBACK",
    "OBJECT_FALLBACK",
    "SVG_TEXT",
    "MATH_TEXT",
    "NOSCRIPT.png",
    "COMMENT_SECRET",
    "LEAKED_TITLE",
    "javascript:",
    "expression(",
    "http-equiv=\"refresh\"",
    "<base",
    "<form",
];

const KEPT_MARKERS: &[&str] = &[
    "KEEP_STYLE_BLOCK",
    "KEEP_ID",
    "KEEP_CLASS",
    "KEEP_DATA_IMAGE",
    "KEEP_REMOTE.png",
    "KEEP_LINK",
    "noopener",
    "KEEP_CELL",
    "KEEP_FONT",
    "KEEP_CSS_TEXT",
    "literal cid:pic@1 stays text",
];

#[test]
fn sanitizer_strips_hostile_vectors_and_keeps_safe_mail_formatting() {
    let hostile = include_str!("fixtures/hostile.html");
    let mut cids = CidImages::new();
    cids.insert("pic@1", "image/png".to_owned(), vec![1, 2, 3, 4]);
    let with_cid = format!("{hostile}<p>literal cid:pic@1 stays text</p><img src=\"cid:pic@1\">");
    let clean = sanitize_html(&with_cid, &cids);
    let lower = clean.to_ascii_lowercase();

    for forbidden in FORBIDDEN_VECTORS {
        assert!(
            !lower.contains(&forbidden.to_ascii_lowercase()),
            "{forbidden:?}"
        );
    }
    for kept in KEPT_MARKERS {
        assert!(clean.contains(kept), "{kept:?}");
    }
    let data_uri = format!("data:image/png;base64,{}", STANDARD.encode([1u8, 2, 3, 4]));
    assert!(clean.contains(&data_uri));

    let text = html_to_text(hostile);
    assert!(!text.contains("LEAKED_TITLE"));
    assert!(!text.contains("KEEP_STYLE_BLOCK"));
    assert!(!text.contains("SCRIPT_IN_BODY"));
    assert!(text.contains("Hello"));
}

#[test]
fn sanitizer_strips_css_import_rules_including_escapes_and_comments() {
    let html = concat!(
        "<style>",
        r#"@import "https://evil.test/a.css";"#,
        r#"@import "https://evil.test/a;b.css";"#,
        r#"@import url(https://evil.test/b.css) screen;"#,
        r#"@\69 mport "https://evil.test/c.css";"#,
        r#"@/*x*/import "https://evil.test/d.css";"#,
        "p { color: red; }",
        "</style><p>Safe</p>",
    );
    let clean = sanitize_html(html, &CidImages::new());
    let lower = clean.to_ascii_lowercase();
    assert!(
        !lower.contains("@import"),
        "all @import rules stripped: {clean}"
    );
    assert!(
        !lower.contains("evil.test"),
        "imported URLs stripped: {clean}"
    );
    assert!(
        clean.contains("color: red"),
        "benign CSS rules preserved: {clean}"
    );
    assert!(clean.contains("Safe"), "body text preserved: {clean}");
}

#[test]
fn sanitizer_blocks_style_block_html_breakout() {
    let cases = [
        concat!(
            "<style>&lt;/style&gt;&lt;meta http-equiv=\"refresh\" ",
            "content=\"0;url=data:text/html,&lt;script&gt;alert(1)&lt;/script&gt;\"&gt;",
            "</style><p>Safe</p>",
        ),
        concat!(
            "<style>\\3c /style\\3e \\3c meta http-equiv=\"refresh\" ",
            "content=\"0;url=data:text/html,alert\"\\3e </style><p>Safe</p>",
        ),
        concat!(
            "<style>p { color: red; } \\3c /style\\3e ",
            "\\3c form action=\"https://evil.test\"\\3e ",
            "\\3c input name=\"pw\"\\3e \\3c /form\\3e </style><p>Safe</p>",
        ),
        concat!(
            "<style>p { color: red; } \\<\\/style\\>",
            "\\<img src=x onerror=alert(1)\\></style><p>Safe</p>",
        ),
    ];

    for html in cases {
        let clean = sanitize_html(html, &CidImages::new());
        let lower = clean.to_ascii_lowercase();
        assert_eq!(
            lower.matches("</style>").count(),
            1,
            "exactly one closing style tag allowed: {clean}"
        );
        let style_start = lower.find("<style").unwrap();
        let body_start = lower[style_start..].find('>').unwrap() + style_start + 1;
        let style_end = lower.find("</style>").unwrap();
        assert!(
            !lower[body_start..style_end].contains('<'),
            "style block must never contain raw '<': {clean}"
        );
        for tag in ["<meta", "<form", "<input", "<script", "<img"] {
            assert!(
                !lower.contains(tag),
                "injected {tag} escaped style: {clean}"
            );
        }
        assert!(
            clean.contains("<p>Safe</p>"),
            "safe body preserved: {clean}"
        );
    }

    let preserved = sanitize_html(
        "<style>p { color: red; } \\3c /style\\3e </style><p>Safe</p>",
        &CidImages::new(),
    );
    assert!(
        preserved.contains("color: red"),
        "benign CSS alongside breakout attempt preserved: {preserved}"
    );
}

#[test]
fn sanitizer_handles_nested_css_functions_image_set_and_deep_nesting() {
    let html = concat!(
        r#"<div style="width: \65 xpression(alert(1 + 2)); color: green">A</div>"#,
        r#"<div style="background: \75 rl('javascript:alert(1)')">B</div>"#,
        r#"<div style='background: image-set("javascript:alert(1)" 1x, "https://cdn.example.com/ok.png" 2x)'>C</div>"#,
        r#"<div style="background: -webkit-image-set(url(javascript:alert(2)) 1x)">D</div>"#,
        r#"<style>@import url("https://evil.test/x.css") supports(display: flex); p { background: url("https://cdn.example.com/bg.png"); }</style>"#,
    );
    let clean = sanitize_html(html, &CidImages::new());
    let lower = clean.to_ascii_lowercase();
    assert!(!lower.contains("javascript:"), "no javascript URL: {clean}");
    assert!(!lower.contains("expression("), "no expression(): {clean}");
    assert!(
        !lower.contains("alert("),
        "nested expression args stripped: {clean}"
    );
    assert!(!lower.contains("@import"), "no @import: {clean}");
    assert!(!lower.contains("evil.test"), "no evil.test: {clean}");
    assert!(
        clean.contains("color: green"),
        "benign inline style kept: {clean}"
    );
    assert!(
        clean.contains("https://cdn.example.com/ok.png"),
        "safe image-set URL kept: {clean}"
    );
    assert!(
        clean.contains("https://cdn.example.com/bg.png"),
        "safe style url() kept: {clean}"
    );

    // Deeply nested CSS blocks must never overflow the stack.
    let deep = format!(
        "<style>{}color:red{}</style>",
        "(".repeat(256),
        ")".repeat(256)
    );
    let deep_clean = sanitize_html(&deep, &CidImages::new());
    assert!(
        deep_clean.contains("<style>"),
        "deeply nested CSS completes cleanly: {deep_clean}"
    );
}

#[test]
fn sanitizer_rejects_svg_and_crafted_mime_types_in_cid_rewrites() {
    let mut cids = CidImages::new();
    cids.insert("svg@1", "image/svg+xml".to_owned(), b"<svg/>".to_vec());
    cids.insert(
        "evil@1",
        r#"image/png"><form action="https://evil.test">"#.to_owned(),
        vec![1, 2, 3],
    );
    cids.insert("ok@1", "IMAGE/PNG".to_owned(), vec![1, 2, 3, 4]);

    let html = r#"<img src="cid:svg@1"><img src="cid:evil@1"><img src="cid:ok@1">"#;
    let clean = sanitize_html(html, &cids);
    let lower = clean.to_ascii_lowercase();

    assert!(
        !lower.contains("data:image/svg"),
        "SVG CID part must not become data URI: {clean}"
    );
    assert!(
        !lower.contains("<form"),
        "crafted CID MIME type must not inject HTML post-ammonia: {clean}"
    );
    let ok_uri = format!("data:image/png;base64,{}", STANDARD.encode([1u8, 2, 3, 4]));
    assert!(
        clean.contains(&ok_uri),
        "safe raster CID image is normalized and embedded: {clean}"
    );
}

fn wire_header(name: &str, value: &str) -> WireHeader {
    WireHeader {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

fn wire_att(
    id: &str,
    mime: &str,
    filename: &str,
    att_id: &str,
    headers: Vec<WireHeader>,
) -> WirePart {
    WirePart {
        part_id: id.to_owned(),
        mime_type: mime.to_owned(),
        filename: filename.to_owned(),
        headers,
        body: WireBody {
            attachment_id: Some(GmailAttachmentId(att_id.to_owned())),
            size: 100,
            data: None,
        },
        parts: Vec::new(),
    }
}

fn wire_html(id: &str, html: &str, headers: Vec<WireHeader>) -> WirePart {
    WirePart {
        part_id: id.to_owned(),
        mime_type: "text/html".to_owned(),
        headers,
        body: WireBody {
            data: Some(URL_SAFE_NO_PAD.encode(html)),
            ..WireBody::default()
        },
        ..WirePart::default()
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds a multi-part MIME fixture with nested message/rfc822 and verifies cid inline selection"
)]
fn payload_handles_unknown_charset_nested_eml_and_cid_inline_rules() {
    let html = r#"<p>See <img src="cid:hero%201@img"> only</p>"#;
    let nested_html = r#"<p>Nested <img src="cid:nested@img"></p>"#;
    let nested = WirePart {
        part_id: "4".to_owned(),
        mime_type: "message/rfc822".to_owned(),
        parts: vec![
            wire_html("4.0", nested_html, Vec::new()),
            wire_att(
                "4.1",
                "image/png",
                "nested-inline.png",
                "att-n-inline",
                vec![wire_header("Content-ID", "<nested@img>")],
            ),
            wire_att(
                "4.2",
                "text/csv",
                "nested-real.csv",
                "att-n-csv",
                vec![wire_header(
                    "Content-Disposition",
                    "attachment; filename=\"nested-real.csv\"",
                )],
            ),
        ],
        ..WirePart::default()
    };
    let root = WirePart {
        mime_type: "multipart/mixed".to_owned(),
        headers: vec![wire_header("Subject", "Attachments")],
        parts: vec![
            wire_html(
                "0",
                html,
                vec![wire_header(
                    "Content-Type",
                    "text/html; charset=x-unknown-fake",
                )],
            ),
            wire_att(
                "1",
                "image/png",
                "hero.png",
                "att-hero",
                vec![wire_header("Content-ID", "<hero 1@img>")],
            ),
            wire_att(
                "2",
                "image/png",
                "unused.png",
                "att-unused",
                vec![
                    wire_header("Content-Disposition", "inline; filename=\"unused.png\""),
                    wire_header("Content-ID", "<unreferenced@img>"),
                ],
            ),
            wire_att(
                "3",
                "application/pdf",
                "doc.pdf",
                "att-pdf",
                vec![wire_header(
                    "Content-Disposition",
                    "inline; filename=\"doc.pdf\"",
                )],
            ),
            nested,
        ],
        ..WirePart::default()
    };

    let parsed = parse_message(root);
    assert_eq!(parsed.raw_body.html.as_deref(), Some(html));
    let inline_ids: Vec<&str> = parsed
        .inline_fetches()
        .filter_map(|i| i.attachment_id.map(GmailAttachmentId::as_str))
        .collect();
    assert_eq!(inline_ids, vec!["att-hero"]);

    let regular_names: Vec<&str> = parsed
        .parts
        .iter()
        .filter(|p| !p.is_inline)
        .map(|p| p.filename.as_str())
        .collect();
    assert_eq!(
        regular_names,
        vec!["unused.png", "doc.pdf", "nested-real.csv"]
    );
}

#[test]
fn parsers_and_sanitizer_never_panic_on_3000_seeded_inputs() {
    let mut seed: u64 = 0x5EED_CAFE_BABE_1234;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let alphabet = b"abcXYZ0123456789 <>\"'():;,=?-_/\\.@%#&!*\r\n\t\x00\xc3\xa9";
    let cids = CidImages::new();

    for _ in 0..3000 {
        let len = usize::try_from(next_u64() % 180).unwrap_or(0);
        let mut raw = Vec::with_capacity(len);
        for _ in 0..len {
            let idx = usize::try_from(next_u64() % u64::try_from(alphabet.len()).unwrap_or(1))
                .unwrap_or(0);
            raw.push(alphabet[idx]);
        }
        let s = String::from_utf8_lossy(&raw);
        std::hint::black_box(parse_address_list(&s));
        std::hint::black_box(decode_encoded_words(&s));
        std::hint::black_box(is_valid_email(&s));
        std::hint::black_box(sanitize_html(&s, &cids));
        std::hint::black_box(html_to_text(&s));
        std::hint::black_box(text_to_html(&s));
        std::hint::black_box(split_quoted_history(&s));
        std::hint::black_box(list_unsubscribe(Some(&s), Some(&s)));
    }
}

const HTML_FUZZ_TOKENS: &[&str] = &[
    "<style>",
    "</style>",
    "<script>",
    "</script>",
    "<iframe src=\"https://evil.test\">",
    "<form action=\"https://evil.test\">",
    "<base href=\"https://evil.test/\">",
    "<svg onload=alert(1)>",
    "<math>",
    "<img src=\"cid:good\">",
    "<img src=\"cid:svg\">",
    "<img src=\"cid:breakout\">",
    "<a href=\"javascript:alert(1)\">x</a>",
    "<a href=\"vbscript:msgbox(1)\">x</a>",
    "<div style=\"background:url(javascript:css_bad_url)\">",
    "<div style=\"width:expression(css_bad_expr)\">",
    "<div onclick=\"alert(1)\" onerror=alert(1)>",
    "<!--",
    "-->",
    "p { color: red; }",
    "\"'",
    "<>",
    "\0",
];

const CSS_FUZZ_TOKENS: &[&str] = &[
    "@import url(\"https://import-leak.test/i.css\");",
    "@\\69mport \"https://import-leak.test/e.css\";",
    "background:url(javascript:css_bad_url);",
    "background:\\75rl(javascript:css_bad_url);",
    "background:src(\"data:image/svg+xml,css_bad_url\");",
    "background:image-set(url(javascript:css_bad_url) 1x);",
    "background:-webkit-image-set(\"data:image/svg+xml,css_bad_url\" 1x);",
    "width:expression(css_bad_expr);",
    "/*comment*/",
    "p { color: red; }",
    "a { ",
    " }",
    "(",
    ")",
    ";",
];

const INLINE_CSS_ENTITY_TOKENS: &[&str] = &[
    "background:&#117;rl(javascript:css_bad_url);",
    "background:&#x75;rl(javascript:css_bad_url);",
    "width:&#101;xpression(css_bad_expr);",
    "background:url(&#106;avascript:css_bad_url);",
];

fn pick_fuzz_string(tokens: &[&str], count: usize, next_u64: &mut impl FnMut() -> u64) -> String {
    let mut out = String::new();
    for _ in 0..count {
        let idx =
            usize::try_from(next_u64() % u64::try_from(tokens.len()).unwrap_or(1)).unwrap_or(0);
        out.push_str(tokens[idx]);
    }
    out
}

fn assert_inline_style_safe(css: &str, cids: &CidImages, next_u64: &mut impl FnMut() -> u64) {
    let entity_tok = INLINE_CSS_ENTITY_TOKENS[usize::try_from(
        next_u64() % u64::try_from(INLINE_CSS_ENTITY_TOKENS.len()).unwrap_or(1),
    )
    .unwrap_or(0)];
    let escaped_attr = format!("{entity_tok}{}", css.replace('"', "&quot;"));
    let inline = format!("<div style=\"{escaped_attr}\">hi</div>");
    let clean_inline = sanitize_html(&inline, cids);
    assert_sanitized_html_safe(&inline, &clean_inline);
    let inline_lower = clean_inline.to_ascii_lowercase();
    for forbidden in [
        "expression(",
        "import-leak.test",
        "css_bad_url",
        "css_bad_expr",
    ] {
        assert!(
            !inline_lower.contains(forbidden),
            "sanitized inline style leaked {forbidden:?}\ninput: {inline:?}\noutput: {clean_inline:?}"
        );
    }
}

#[test]
fn sanitizer_fuzzer_enforces_security_invariants_on_html_css_and_cids() {
    let mut cids = CidImages::new();
    cids.insert("good", "image/png".to_owned(), vec![0x89, b'P', b'N', b'G']);
    cids.insert(
        "svg",
        "image/svg+xml".to_owned(),
        b"<svg onload=alert(1)>".to_vec(),
    );
    cids.insert(
        "breakout",
        "image/png\"><script>alert(1)</script><img src=\"".to_owned(),
        vec![1, 2, 3],
    );

    let mut seed: u64 = 0x5EC0_F022_C1D0_9999;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for _ in 0..1_500 {
        let count = 1 + usize::try_from(next_u64() % 10).unwrap_or(0);
        let html = pick_fuzz_string(HTML_FUZZ_TOKENS, count, &mut next_u64);
        let clean = sanitize_html(&html, &cids);
        assert_sanitized_html_safe(&html, &clean);
    }

    for _ in 0..1_500 {
        let count = 1 + usize::try_from(next_u64() % 8).unwrap_or(0);
        let css = pick_fuzz_string(CSS_FUZZ_TOKENS, count, &mut next_u64);
        let wrapped =
            format!("<style>{css}</style><img src=\"cid:svg\"><img src=\"cid:breakout\">");
        let clean = sanitize_html(&wrapped, &cids);
        assert_sanitized_html_safe(&wrapped, &clean);
        assert_sanitized_style_blocks_safe(&wrapped, &clean);
        assert_inline_style_safe(&css, &cids, &mut next_u64);
    }

    fuzz_parse_message_to_render(&mut next_u64);
}

fn fuzz_parse_message_to_render(next_u64: &mut impl FnMut() -> u64) {
    const CHARSETS: &[&str] = &[
        "text/html; charset=utf-8",
        "text/html; charset=windows-1252",
        "text/html; charset=bogus-9999",
        "text/html",
    ];
    const HOSTILE_MIMES: &[&str] = &[
        "image/png",
        "image/svg+xml",
        "text/html",
        "image/png\"><script>alert(1)</script><img src=\"",
    ];
    const CID_HEADERS: &[&str] = &[
        "<good>",
        "<svg>",
        "<breakout>",
        "breakout\" onclick=\"alert(1)",
    ];

    for _ in 0..500 {
        let count = 1 + usize::try_from(next_u64() % 6).unwrap_or(0);
        let html = pick_fuzz_string(HTML_FUZZ_TOKENS, count, next_u64);
        let ct = CHARSETS[usize::try_from(next_u64() % 4).unwrap_or(0)];
        let att_mime = HOSTILE_MIMES[usize::try_from(next_u64() % 4).unwrap_or(0)];
        let cid_hdr = CID_HEADERS[usize::try_from(next_u64() % 4).unwrap_or(0)];
        let root = WirePart {
            mime_type: "multipart/related".to_owned(),
            parts: vec![
                wire_html("0", &html, vec![wire_header("Content-Type", ct)]),
                WirePart {
                    part_id: "1".to_owned(),
                    mime_type: att_mime.to_owned(),
                    filename: "pic".to_owned(),
                    headers: vec![
                        wire_header("Content-ID", cid_hdr),
                        wire_header("Content-Disposition", "inline"),
                    ],
                    body: WireBody {
                        attachment_id: None,
                        size: 21,
                        data: Some(URL_SAFE_NO_PAD.encode(b"<svg onload=alert(1)>")),
                    },
                    parts: Vec::new(),
                },
            ],
            ..WirePart::default()
        };
        let parsed = parse_message(root);
        let mut cids = CidImages::new();
        for att in &parsed.parts {
            if let (Some(cid), Some(data)) = (&att.content_id, &att.inline_data) {
                cids.insert(cid, att.mime_type.clone(), data.clone());
            }
        }
        let rendered = parsed.raw_body.render(&cids, false);
        assert_sanitized_html_safe(&html, &rendered.html);
        if let Some(quote) = &rendered.quote_html {
            assert_sanitized_html_safe(&html, quote);
        }
    }
}

fn assert_sanitized_html_safe(input: &str, clean: &str) {
    let lower = clean.to_ascii_lowercase();
    let mut html_outside_style = String::with_capacity(lower.len());
    let mut rest = lower.as_str();
    while let Some(start) = rest.find("<style") {
        html_outside_style.push_str(&rest[..start]);
        let after_tag = &rest[start..];
        let Some(gt) = after_tag.find('>') else {
            html_outside_style.push_str(after_tag);
            rest = "";
            break;
        };
        let body = &after_tag[gt + 1..];
        let (css, tail) = match body.find("</style>") {
            Some(end) => (&body[..end], &body[end + 8..]),
            None => (body, ""),
        };
        assert!(
            !css.contains('<'),
            "sanitized <style> contained unescaped '<'\ninput: {input:?}\noutput: {clean:?}"
        );
        rest = tail;
    }
    html_outside_style.push_str(rest);

    for forbidden in [
        "<script",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "<base",
        "<svg",
        "<math",
        "javascript:",
        "vbscript:",
        "data:image/svg",
        "data:text/html",
        "onclick=",
        "onerror=",
        "onload=",
        "css_bad_url",
        "css_bad_expr",
    ] {
        assert!(
            !html_outside_style.contains(forbidden),
            "sanitized HTML leaked {forbidden:?}\ninput: {input:?}\noutput: {clean:?}"
        );
    }
}

fn assert_sanitized_style_blocks_safe(input: &str, clean: &str) {
    let lower = clean.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(start) = rest.find("<style") {
        let after_tag = &rest[start..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        let body = &after_tag[gt + 1..];
        let (css, tail) = match body.find("</style>") {
            Some(end) => (&body[..end], &body[end + 8..]),
            None => (body, ""),
        };
        for forbidden_css in [
            "expression(",
            "css_bad_url",
            "css_bad_expr",
            "import-leak.test",
        ] {
            assert!(
                !css.contains(forbidden_css),
                "sanitized <style> leaked {forbidden_css:?}\ninput: {input:?}\noutput: {clean:?}"
            );
        }
        rest = tail;
    }
}

#[test]
fn only_a_quote_that_ends_the_message_is_folded_away() {
    let attribution = r#"<div class="moz-cite-prefix">On 02/11/26 09:00, Ana wrote:<br></div>"#;
    let quote = r#"<blockquote type="cite" cite="mid:q1"><p>The earlier question</p><blockquote type="cite"><p>Older still</p></blockquote></blockquote>"#;

    let below = format!("{attribution}{quote}<p>Answer written below the quote</p>");
    assert_eq!(
        split_quoted_history(&below),
        (below.as_str(), None),
        "a reply below the quote stays in view"
    );

    let between =
        format!("<p>First point</p>{attribution}{quote}<p>Second point, after the quote</p>");
    assert_eq!(
        split_quoted_history(&between),
        (between.as_str(), None),
        "a reply around the quote stays in view"
    );

    let above = format!("<p>Answer written above</p>{attribution}{quote}<br>");
    let (shown, folded) = split_quoted_history(&above);
    assert_eq!(
        shown,
        format!("<p>Answer written above</p>{attribution}"),
        "a quote that ends the message is folded"
    );
    assert_eq!(folded, Some(format!("{quote}<br>").as_str()));

    let outlook = r#"<p>Outlook reply</p><div id="appendonsend"></div><hr><div id="divRplyFwdMsg">From: Ana</div><div>The earlier question</div>"#;
    let (shown, folded) = split_quoted_history(outlook);
    assert_eq!(shown, "<p>Outlook reply</p>");
    assert!(folded.is_some_and(|q| q.contains("The earlier question")));
}

#[test]
fn an_email_forwarded_as_an_attachment_is_listed_as_one() {
    let forwarded = WirePart {
        part_id: "1".to_owned(),
        mime_type: "message/rfc822".to_owned(),
        filename: "Trip plan.eml".to_owned(),
        body: WireBody {
            attachment_id: Some(GmailAttachmentId("att-eml".to_owned())),
            size: 4096,
            data: None,
        },
        parts: vec![
            wire_html("1.0", "<p>The forwarded mail</p>", Vec::new()),
            wire_att(
                "1.1",
                "application/pdf",
                "tickets.pdf",
                "att-tickets",
                vec![wire_header(
                    "Content-Disposition",
                    "attachment; filename=\"tickets.pdf\"",
                )],
            ),
        ],
        ..WirePart::default()
    };
    let root = WirePart {
        mime_type: "multipart/mixed".to_owned(),
        parts: vec![
            wire_html("0", "<p>See the attached email.</p>", Vec::new()),
            forwarded,
        ],
        ..WirePart::default()
    };

    let parsed = parse_message(root);
    assert_eq!(
        parsed.raw_body.html.as_deref(),
        Some("<p>See the attached email.</p>")
    );
    let listed: Vec<(&str, &str, Option<&str>)> = parsed
        .parts
        .iter()
        .filter(|p| !p.is_inline)
        .map(|p| {
            (
                p.filename.as_str(),
                p.mime_type.as_str(),
                p.attachment_id.as_ref().map(GmailAttachmentId::as_str),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            ("Trip plan.eml", "message/rfc822", Some("att-eml")),
            ("tickets.pdf", "application/pdf", Some("att-tickets")),
        ]
    );
}

#[test]
fn pictures_in_the_body_and_in_the_quote_get_different_content_ids() {
    let one = STANDARD.encode(b"first picture");
    let two = STANDARD.encode(b"second picture");
    let body = format!(r#"<p><img src="data:image/png;base64,{one}"></p>"#);
    let quote = format!(
        r#"<p><img src="data:image/png;base64,{two}"><img src="data:image/png;base64,{one}"></p>"#
    );

    let (body_html, mut parts) = data_images_to_cid(&body, &[]);
    let (quote_html, more) = data_images_to_cid(&quote, &parts);
    parts.extend(more);

    let first = &parts[0].content_id;
    assert!(body_html.contains(&format!("cid:{first}")));
    let ids: Vec<&str> = parts.iter().map(|p| p.content_id.as_str()).collect();
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        ids.len(),
        "each attached picture has its own id: {ids:?}"
    );
    let second = parts
        .iter()
        .find(|p| p.data == b"second picture")
        .map(|p| p.content_id.as_str())
        .unwrap();
    assert_ne!(second, first.as_str());
    assert!(quote_html.contains(&format!("cid:{second}")));
    assert!(
        quote_html.contains(&format!("cid:{first}")),
        "the same picture in the quote reuses the body's part"
    );
}

#[test]
fn outgoing_mime_round_trip_preserves_headers_attachments_and_unique_cids() {
    use supermonkey_lib::mime::{DRAFT_HEADER, OutAttachment, Outgoing, build_mime};
    use supermonkey_lib::model::{Addr, DraftId, Millis};

    let pic_a = STANDARD.encode(b"png-bytes-a");
    let pic_b = STANDARD.encode(b"png-bytes-b");
    let raw_body = format!(r#"<p>Hello</p><img src="data:image/png;base64,{pic_a}">"#);
    let raw_quote =
        format!(r#"<blockquote><img src="data:image/png;base64,{pic_b}"></blockquote>"#);
    let (body_html, mut inline) = data_images_to_cid(&raw_body, &[]);
    let (quote_html, more) = data_images_to_cid(&raw_quote, &inline);
    inline.extend(more);

    let draft_id = DraftId("sm-roundtrip-1".to_owned());
    let att = OutAttachment {
        filename: "report.pdf".to_owned(),
        mime_type: "application/pdf".to_owned(),
        data: b"%PDF-1.7 sample".to_vec(),
    };
    let raw = build_mime(&Outgoing {
        from: &Addr::named("Ana Café", "ana@acme.test"),
        to: &[Addr::named("Bob", "bob@x.test")],
        cc: &[Addr::new("carol@x.test")],
        bcc: &[Addr::new("hidden@x.test")],
        subject: "Q4 — Plan",
        body_html: &body_html,
        quote_html: Some(&quote_html),
        in_reply_to: Some("<parent@x.test>"),
        references: &["<root@x.test>".to_owned(), "<parent@x.test>".to_owned()],
        draft_id: Some(&draft_id),
        attachments: &[att],
        inline: &inline,
        date: Millis(1_762_000_000_000),
    })
    .unwrap();
    let text = String::from_utf8(raw).expect("built MIME is valid UTF-8");
    assert!(
        text.contains(&format!("{DRAFT_HEADER}: sm-roundtrip-1")),
        "draft id header is preserved"
    );
    assert!(text.contains("bob@x.test"), "To recipient present");
    assert!(text.contains("carol@x.test"), "Cc recipient present");
    assert!(text.contains("hidden@x.test"), "Bcc recipient present");
    assert!(
        text.contains("<parent@x.test>"),
        "In-Reply-To header present"
    );
    assert!(text.contains("report.pdf"), "attachment filename present");

    let mut seen_cids = std::collections::HashSet::new();
    for part in &inline {
        assert!(
            seen_cids.insert(part.content_id.as_str()),
            "every inline part has a distinct Content-ID"
        );
        assert!(
            text.contains(&format!("<{}>", part.content_id)),
            "inline Content-ID {} emitted in MIME",
            part.content_id
        );
    }
}
