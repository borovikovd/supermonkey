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
                    || rel == "host/mod.rs",
                "axum may only be used in host/web.rs, host/mod.rs dev bridge, testkit/, or e2e_server (found in {rel})"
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
            "host" if rel != "host/mod.rs" => {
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

#[test]
fn tauri_commands_match_ipc_command_table() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let ipc_src = fs::read_to_string(src_root.join("model/ipc.rs")).expect("read model/ipc.rs");
    let block = ipc_src
        .split("commands! {")
        .nth(1)
        .and_then(|s| s.split("\n}").next())
        .expect("commands! block in model/ipc.rs");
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
    assert!(!ipc_names.is_empty(), "model/ipc.rs must declare commands");

    let mod_src = fs::read_to_string(src_root.join("host/commands/mod.rs"))
        .expect("read host/commands/mod.rs");
    let handler_block = mod_src
        .split("tauri::generate_handler![")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .expect("tauri::generate_handler! in host/commands/mod.rs");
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
        "tauri::generate_handler! must match model/ipc.rs Command variants 1-to-1"
    );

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
    assert_eq!(
        defined_names, ipc_names,
        "#[tauri::command] functions in host/commands/ must match model/ipc.rs Command variants 1-to-1"
    );
}
