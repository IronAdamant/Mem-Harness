//! Automated documentation, version, ownership, and role-kernel parity check (`#190`).
//!
//! Catches stale docs ("nine"/"ten" backend counts, missing role kernels,
//! version drift across manifests, or dropped single-owner deduplication entries).

use mh_core::config::ROLE_KERNELS;
use mh_core::Config;
use mh_json::Value;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(rel: &str) -> String {
    let p = repo_root().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn versions_match_across_cargo_server_and_npm_manifests() {
    let ver = env!("CARGO_PKG_VERSION");

    // Root Cargo.toml workspace.package.version
    let cargo_toml = read("Cargo.toml");
    assert!(
        cargo_toml.contains(&format!("version = \"{ver}\"")),
        "Cargo.toml workspace version must be {ver}"
    );

    // MCP Registry server.json
    let server_json = mh_json::parse(&read("server.json")).unwrap();
    assert_eq!(
        server_json.get("version").and_then(Value::as_str),
        Some(ver)
    );
    let pkg_ver = server_json
        .get("packages")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|p| p.get("version"))
        .and_then(Value::as_str);
    assert_eq!(pkg_ver, Some(ver));

    // npm launcher & platform packages
    for rel in [
        "npm/mem-harness/package.json",
        "npm/mem-harness-darwin-arm64/package.json",
        "npm/mem-harness-darwin-x64/package.json",
        "npm/mem-harness-linux-arm64/package.json",
        "npm/mem-harness-linux-x64/package.json",
        "npm/mem-harness-windows-x64/package.json",
    ] {
        let pkg = mh_json::parse(&read(rel)).unwrap();
        assert_eq!(
            pkg.get("version").and_then(Value::as_str),
            Some(ver),
            "{rel} version mismatch"
        );
    }
}

#[test]
fn docs_and_config_agree_on_fourteen_backends_thirteen_ownerships_and_eight_role_kernels() {
    let cfg = Config::builtin();
    assert_eq!(cfg.backends.len(), 14, "must front all 14 backends");
    assert_eq!(
        cfg.ownership.len(),
        13,
        "must preserve all 13 single-owner deduplication entries"
    );

    let readme = read("README.md");
    assert!(
        readme.contains("fourteen std-only"),
        "README must state fourteen tools"
    );
    assert!(
        !readme.contains("eleven std-only") && !readme.contains("ten std-only"),
        "README must not contain stale backend counts"
    );
    for tool in ["Mnema", "Atlas", "Praxis", "Velum"] {
        assert!(readme.contains(tool), "README.md missing `{tool}`");
    }

    let backend_lib = read("crates/mh-backend/src/lib.rs");
    assert!(
        !backend_lib.contains("eleven suite tools") && !backend_lib.contains("nine suite tools"),
        "mh-backend lib.rs still has stale suite tool count"
    );

    let server_raw = read("server.json");
    assert!(
        server_raw.contains("fourteen")
            && !server_raw.contains("eleven")
            && !server_raw.contains("ten std-only"),
        "server.json must describe fourteen suite tools"
    );

    // Every Role Kernel + scout_brief + legacy cards must exist in builtin config and README.
    for role in ROLE_KERNELS {
        assert!(
            cfg.templates.texts.contains_key(*role),
            "default-harness.json missing Role Kernel `{role}`"
        );
        assert!(
            readme.contains(&format!("`{role}`")),
            "README.md missing Role Kernel `{role}`"
        );
    }
    for extra in [
        "scout_brief",
        "reviewer",
        "finisher",
        "checker",
        "handback",
        "review",
        "lead",
    ] {
        assert!(
            cfg.templates.texts.contains_key(extra),
            "default-harness.json missing template `{extra}`"
        );
        assert!(
            readme.contains(&format!("`{extra}`")),
            "README.md missing template `{extra}`"
        );
    }
}
