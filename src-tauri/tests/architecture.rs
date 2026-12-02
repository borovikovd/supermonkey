#![expect(
    clippy::expect_used,
    reason = "integration tests fail via expect on broken invariants"
)]

use std::fs;
use std::path::{Path, PathBuf};

const SPEC_FORBIDDEN_CRATES: [&str; 18] = [
    "rusqlite",
    "reqwest",
    "tokio",
    "tokio_util",
    "tauri",
    "axum",
    "ammonia",
    "html5ever",
    "mail_builder",
    "encoding_rs",
    "base64",
    "parking_lot",
    "xattr",
    "tracing",
    "std::fs",
    "std::net",
    "std::process",
    "std::env",
];

const SPEC_FORBIDDEN_TOKENS: [&str; 4] = ["async ", ".await", "Mutex", "Arc<"];

const IMPL_EDGES: [(&str, &[&str]); 9] = [
    (
        "query",
        &[
            "mime", "gmail", "store", "runtime", "screens", "sync", "host", "shell", "testkit",
        ],
    ),
    (
        "snooze_text",
        &[
            "mime", "gmail", "store", "runtime", "screens", "sync", "host", "shell", "testkit",
        ],
    ),
    (
        "mime",
        &[
            "gmail", "store", "runtime", "screens", "sync", "host", "shell", "testkit",
        ],
    ),
    (
        "gmail",
        &[
            "store", "runtime", "screens", "sync", "host", "shell", "testkit",
        ],
    ),
    (
        "store",
        &[
            "mime", "gmail", "runtime", "screens", "sync", "host", "shell", "testkit",
        ],
    ),
    ("runtime", &["host", "shell", "testkit"]),
    ("screens", &["host", "shell", "testkit"]),
    ("sync", &["host", "shell", "testkit"]),
    ("host", &["mime", "gmail", "store", "shell", "testkit"]),
];

const CONTRACT_FREE: [&str; 5] = ["mime", "gmail", "store", "query", "snooze_text"];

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
    src.split("#[cfg(test)]\nmod tests").next().unwrap_or(src)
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

fn mentions(source: &str, needle: &str) -> bool {
    source.lines().any(|line| line.contains(needle))
}

fn sources() -> Vec<(String, String)> {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    assert!(!files.is_empty(), "src/ must contain Rust files");
    files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&src_root)
                .expect("path inside src")
                .to_string_lossy()
                .replace('\\', "/");
            let full = fs::read_to_string(&path).expect("read source file");
            (rel, prod_source(&full).to_owned())
        })
        .collect()
}

fn impl_module(rel: &str) -> Option<&str> {
    let rest = rel.strip_prefix("impl_/")?;
    let first = rest.split('/').next()?;
    Some(first.strip_suffix(".rs").unwrap_or(first))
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
fn source_tree_has_only_spec_impl_and_entry_points() {
    for (rel, _) in sources() {
        let top = rel.split('/').next().unwrap_or("");
        assert!(
            matches!(top, "spec" | "impl_" | "bin" | "lib.rs" | "main.rs"),
            "{rel} must live under spec/, impl_/ or bin/"
        );
    }
}

#[test]
fn spec_reads_nothing_from_impl_and_does_no_io() {
    for (rel, prod) in sources() {
        if !rel.starts_with("spec/") {
            continue;
        }
        assert!(
            !mentions(&prod, "crate::impl_"),
            "spec/ must not depend on impl_ (found in {rel})"
        );
        for name in SPEC_FORBIDDEN_CRATES {
            assert!(
                !mentions_crate(&prod, name),
                "spec/ must not use {name} (found in {rel})"
            );
        }
        for token in SPEC_FORBIDDEN_TOKENS {
            assert!(
                !mentions(&prod, token),
                "spec/ must not contain `{token}` (found in {rel})"
            );
        }
        let boilerplate = rel.starts_with("spec/contract/") || rel.starts_with("spec/vocabulary/");
        assert!(
            boilerplate || !mentions(&prod, "macro_rules!"),
            "spec/ rule files must not define macros (found in {rel})"
        );
        assert!(
            boilerplate || rel == "spec/mod.rs" || !mentions(&prod, "#[cfg(test)]"),
            "spec/ rule files keep their tests in tests/spec (found in {rel})"
        );
        if rel.starts_with("spec/vocabulary/") {
            assert!(
                !mentions(&prod, "crate::spec::contract"),
                "spec/vocabulary must not depend on spec/contract (found in {rel})"
            );
        }
    }
}

#[test]
fn impl_external_crates_stay_in_their_adapter() {
    for (rel, prod) in sources() {
        let module = impl_module(&rel).unwrap_or("");
        if mentions_crate(&prod, "rusqlite") {
            assert_eq!(
                module, "store",
                "rusqlite may only be used in impl_/store (found in {rel})"
            );
        }
        if mentions_crate(&prod, "reqwest") {
            assert_eq!(
                module, "gmail",
                "reqwest may only be used in impl_/gmail (found in {rel})"
            );
        }
        if mentions_crate(&prod, "tauri") {
            assert_eq!(
                module, "shell",
                "tauri may only be used in impl_/shell (found in {rel})"
            );
        }
        if mentions_crate(&prod, "axum") {
            assert!(
                rel == "impl_/host/web.rs"
                    || module == "testkit"
                    || rel == "bin/e2e_server.rs"
                    || rel == "impl_/shell/mod.rs",
                "axum may only be used in the web bridge, the dev bridge, testkit or e2e_server (found in {rel})"
            );
        }
    }
}

#[test]
fn impl_module_edges_hold() {
    for (rel, prod) in sources() {
        let Some(module) = impl_module(&rel) else {
            continue;
        };
        for (from, forbidden) in IMPL_EDGES {
            if module != from {
                continue;
            }
            for to in forbidden {
                assert!(
                    !mentions(&prod, &format!("crate::impl_::{to}")),
                    "impl_/{from} must not depend on impl_/{to} (found in {rel})"
                );
            }
        }
        if CONTRACT_FREE.contains(&module) {
            assert!(
                !mentions(&prod, "crate::spec::contract"),
                "impl_/{module} must not depend on spec/contract (found in {rel})"
            );
        }
    }
}
