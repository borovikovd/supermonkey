#![expect(
    clippy::expect_used,
    reason = "integration tests fail via expect on broken invariants"
)]

use std::fs;
use std::path::{Path, PathBuf};

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read directory").flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn prod_source(src: &str) -> &str {
    src.split("#[cfg(test)]").next().unwrap_or(src)
}

fn mentions_crate(source: &str, name: &str) -> bool {
    let patterns = [
        format!("use {name}::"),
        format!("use {name};"),
        format!("{name}::"),
    ];
    source.lines().any(|line| {
        let trimmed = line.trim();
        patterns.iter().any(|p| trimmed.contains(p))
    })
}

fn mentions_module(source: &str, module: &str) -> bool {
    let pattern = format!("crate::{module}");
    source.lines().any(|line| line.contains(&pattern))
}

#[test]
fn workspace_has_only_app_and_fake_gmail() {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("read Cargo.toml");
    assert!(
        manifest.contains("\"crates/sm-fake-gmail\""),
        "workspace must include sm-fake-gmail"
    );
    for old in [
        "sm-domain",
        "sm-mime",
        "sm-gmail",
        "sm-store",
        "sm-ipc",
        "sm-core",
        "sm-bridge",
        "sm-testkit",
    ] {
        assert!(
            !manifest.contains(old),
            "old crate {old} must not exist in Cargo.toml"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "single table-driven pass enforces external crate and module layering across src-tauri/src"
)]
fn module_and_external_crate_boundaries_hold() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    assert!(!files.is_empty(), "src/ must contain Rust files");

    for path in files {
        let rel = path
            .strip_prefix(&src_root)
            .expect("path inside src")
            .to_string_lossy()
            .replace('\\', "/");
        let full = fs::read_to_string(&path).expect("read source file");
        let prod = prod_source(&full);

        let top = rel.split('/').next().unwrap_or("");

        if mentions_crate(prod, "rusqlite") {
            assert_eq!(
                top, "db",
                "rusqlite may only be used in db/ (found in {rel})"
            );
        }
        if mentions_crate(prod, "reqwest") {
            assert_eq!(
                top, "gmail",
                "reqwest may only be used in gmail/ (found in {rel})"
            );
        }
        if mentions_crate(prod, "tauri") {
            assert!(
                top == "host" && rel != "host/session.rs" && rel != "host/web.rs",
                "tauri may only be used in native host/ files (found in {rel})"
            );
        }
        if mentions_crate(prod, "axum") {
            assert!(
                rel == "host/web.rs"
                    || top == "testkit"
                    || rel == "bin/e2e_server.rs"
                    || rel == "host/app.rs",
                "axum may only be used in host/web.rs, host/app.rs dev bridge, testkit/, or e2e_server (found in {rel})"
            );
        }

        match top {
            "model" => {
                for forbidden in ["mime", "gmail", "db", "engine", "host", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "model/ must not depend on {forbidden} (found in {rel})"
                    );
                }
            }
            "mime" => {
                for forbidden in ["gmail", "db", "engine", "host", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "mime/ must not depend on {forbidden} (found in {rel})"
                    );
                }
            }
            "gmail" => {
                for forbidden in ["db", "engine", "host", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "gmail/ must not depend on {forbidden} (found in {rel})"
                    );
                }
            }
            "db" => {
                for forbidden in ["mime", "gmail", "engine", "host", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "db/ must not depend on {forbidden} (found in {rel})"
                    );
                }
            }
            "engine" => {
                for forbidden in ["host", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "engine/ must not depend on {forbidden} (found in {rel})"
                    );
                }
                assert!(
                    !prod.contains("pool.with("),
                    "engine/ must use async ReadPool::read instead of blocking pool.with (found in {rel})"
                );
            }
            "host" if rel != "host/app.rs" => {
                for forbidden in ["mime", "gmail", "db", "testkit"] {
                    assert!(
                        !mentions_module(prod, forbidden),
                        "{rel} must not depend on {forbidden}"
                    );
                }
            }
            _ => {}
        }
    }
}

fn pascal_to_snake(name: &str) -> String {
    let mut out = String::new();
    for (idx, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn defined_tauri_command_names(src_root: &Path) -> Vec<String> {
    let mut cmd_files = Vec::new();
    collect_rs_files(&src_root.join("host/commands"), &mut cmd_files);
    let mut defined_names = Vec::new();
    for file in cmd_files {
        let text = fs::read_to_string(&file).expect("read command file");
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if line.trim().starts_with("#[tauri::command")
                && let Some(fn_line) = lines.get(i + 1)
                && let Some(after_fn) = fn_line.split("fn ").nth(1)
                && let Some((name, _)) = after_fn.split_once('(')
            {
                defined_names.push(name.trim().to_owned());
            }
        }
    }
    defined_names.sort();
    defined_names
}

#[test]
fn tauri_commands_match_ipc_command_table() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let ipc_src = fs::read_to_string(src_root.join("model/ipc/commands.rs"))
        .expect("read model/ipc/commands.rs");
    let block = ipc_src
        .split("commands! {")
        .nth(1)
        .and_then(|s| s.split("\n}").next())
        .expect("commands! block in model/ipc/commands.rs");
    let mut ipc_names = Vec::new();
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some((variant, _)) = trimmed.split_once(" {")
            && variant.chars().next().is_some_and(char::is_uppercase)
        {
            ipc_names.push(pascal_to_snake(variant));
        }
    }
    ipc_names.sort();
    assert!(
        !ipc_names.is_empty(),
        "model/ipc/commands.rs must declare commands"
    );

    let handler_src = fs::read_to_string(src_root.join("host/commands/handler.rs"))
        .expect("read host/commands/handler.rs");
    let handler_block = handler_src
        .split("tauri::generate_handler![")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .expect("tauri::generate_handler! in host/commands/handler.rs");
    let mut handler_names: Vec<String> = handler_block
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let clean = l.trim_end_matches(',');
            clean.rsplit("::").next().unwrap_or(clean).to_owned()
        })
        .collect();
    handler_names.sort();

    assert_eq!(
        handler_names, ipc_names,
        "tauri::generate_handler! must match model/ipc/commands.rs Command variants 1-to-1"
    );
    assert_eq!(
        defined_tauri_command_names(&src_root),
        ipc_names,
        "#[tauri::command] functions in host/commands/ must match model/ipc/commands.rs Command variants 1-to-1"
    );
}

fn skip_balanced(s: &str, open: char, close: char) -> Option<&str> {
    let mut chars = s.chars();
    if chars.next() != Some(open) {
        return None;
    }
    let mut depth = 1usize;
    while let Some(ch) = chars.next() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(chars.as_str());
            }
        }
    }
    None
}

fn strip_visibility(s: &str) -> (&str, bool) {
    let Some(rest) = s.strip_prefix("pub") else {
        return (s, false);
    };
    if rest.starts_with('(') {
        let after = skip_balanced(rest, '(', ')').unwrap_or(rest);
        (after.trim_start(), true)
    } else if rest.starts_with(char::is_whitespace) {
        (rest.trim_start(), true)
    } else {
        (s, false)
    }
}

fn consume_reexport_item<'a>(rest: &'a str, rel: &str) -> Result<&'a str, String> {
    let mut cur = rest.trim_start();
    while let Some(after_hash) = cur.strip_prefix('#') {
        let bracketed = after_hash.trim_start();
        let Some(after_attr) = skip_balanced(bracketed, '[', ']') else {
            return Err(format!("unterminated attribute in {rel}"));
        };
        cur = after_attr.trim_start();
    }
    let (after_vis, is_pub) = strip_visibility(cur);
    if let Some(after_mod) = after_vis.strip_prefix("mod")
        && after_mod.starts_with(char::is_whitespace)
    {
        let after_name = after_mod
            .trim_start()
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
            .trim_start();
        if let Some(next) = after_name.strip_prefix(';') {
            return Ok(next);
        }
        return Err(format!(
            "{rel} must only declare external `mod name;` submodules (no inline `mod {{ ... }}`)"
        ));
    }
    if is_pub
        && let Some(after_use) = after_vis.strip_prefix("use")
        && after_use.starts_with(char::is_whitespace)
    {
        let mut depth = 0usize;
        for (idx, ch) in after_use.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                ';' if depth == 0 => return Ok(&after_use[idx + 1..]),
                _ => {}
            }
        }
        return Err(format!("unterminated `use` re-export in {rel}"));
    }
    let snippet: String = cur.chars().take(48).collect();
    Err(format!(
        "{rel} must contain only `mod` declarations and `pub use` re-exports (found: {snippet:?})"
    ))
}

#[test]
fn mod_rs_files_only_declare_and_reexport() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    let mod_files: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("mod.rs"))
        .collect();
    assert!(!mod_files.is_empty(), "src/ must contain mod.rs files");

    for path in mod_files {
        let rel = path
            .strip_prefix(&src_root)
            .expect("path inside src")
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).expect("read mod.rs");
        let mut rest = text.trim_start();
        while !rest.is_empty() {
            let next = consume_reexport_item(rest, &rel);
            assert!(next.is_ok(), "{}", next.err().unwrap_or_default());
            rest = next.unwrap_or("").trim_start();
        }
    }
}
