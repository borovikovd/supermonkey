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

fn mentions_path(source: &str, path: &str) -> bool {
    let pattern = format!("crate::{path}");
    source.lines().any(|line| line.contains(&pattern))
}

fn check_app_surface(rel: &str, sub: &str, prod: &str) {
    assert!(
        !mentions_path(prod, "infra"),
        "Surface 1 app/ must never depend on infra/ (found in {rel})"
    );
    for forbidden_crate in [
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
    ] {
        assert!(
            !mentions_crate(prod, forbidden_crate),
            "Surface 1 app/ must stay pure and not use {forbidden_crate} (found in {rel})"
        );
    }
    match sub {
        "model" => {
            for forbidden in ["app::contract", "app::effects", "app::usecases"] {
                assert!(
                    !mentions_path(prod, forbidden),
                    "app/model/ must not depend on {forbidden} (found in {rel})"
                );
            }
        }
        "contract" => {
            for forbidden in ["app::effects", "app::usecases"] {
                assert!(
                    !mentions_path(prod, forbidden),
                    "app/contract/ must not depend on {forbidden} (found in {rel})"
                );
            }
        }
        "effects.rs" => {
            assert!(
                !mentions_path(prod, "app::usecases"),
                "app/effects.rs must not depend on app::usecases (found in {rel})"
            );
        }
        _ => {}
    }
}

const INFRA_EDGES: [(&str, &[&str]); 5] = [
    (
        "mime",
        &[
            "infra::gmail",
            "infra::store",
            "infra::engine",
            "infra::host",
            "infra::shell",
            "infra::testkit",
            "app::contract",
            "app::effects",
            "app::usecases",
        ],
    ),
    (
        "gmail",
        &[
            "infra::store",
            "infra::engine",
            "infra::host",
            "infra::shell",
            "infra::testkit",
            "app::contract",
            "app::effects",
            "app::usecases",
        ],
    ),
    (
        "store",
        &[
            "infra::mime",
            "infra::gmail",
            "infra::engine",
            "infra::host",
            "infra::shell",
            "infra::testkit",
            "app::contract",
            "app::effects",
            "app::usecases",
        ],
    ),
    ("engine", &["infra::host", "infra::shell", "infra::testkit"]),
    (
        "host",
        &[
            "infra::mime",
            "infra::gmail",
            "infra::store",
            "infra::shell",
            "infra::testkit",
        ],
    ),
];

fn check_infra_surface(rel: &str, sub: &str, prod: &str) {
    for (module, forbidden) in INFRA_EDGES {
        if module != sub {
            continue;
        }
        for path in forbidden {
            assert!(
                !mentions_path(prod, path),
                "infra/{module}/ must not depend on {path} (found in {rel})"
            );
        }
    }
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
fn two_surface_and_external_crate_boundaries_hold() {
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

        let mut parts = rel.split('/');
        let top = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");

        if mentions_crate(prod, "rusqlite") {
            assert_eq!(
                (top, sub),
                ("infra", "store"),
                "rusqlite may only be used in infra/store/ (found in {rel})"
            );
        }
        if mentions_crate(prod, "reqwest") {
            assert_eq!(
                (top, sub),
                ("infra", "gmail"),
                "reqwest may only be used in infra/gmail/ (found in {rel})"
            );
        }
        if mentions_crate(prod, "tauri") {
            assert_eq!(
                (top, sub),
                ("infra", "shell"),
                "tauri may only be used in infra/shell/ (found in {rel})"
            );
        }
        if mentions_crate(prod, "axum") {
            assert!(
                rel == "infra/host/web.rs"
                    || (top == "infra" && sub == "testkit")
                    || rel == "bin/e2e_server.rs"
                    || rel == "infra/shell/mod.rs",
                "axum may only be used in infra/host/web.rs, infra/shell/mod.rs dev bridge, infra/testkit/, or e2e_server (found in {rel})"
            );
        }

        if top == "app" {
            check_app_surface(&rel, sub, prod);
        } else if top == "infra" {
            check_infra_surface(&rel, sub, prod);
        }
    }
}
