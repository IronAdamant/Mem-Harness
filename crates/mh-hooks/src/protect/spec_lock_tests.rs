use super::*;

#[test]
fn parses_manifest_and_blocks_ancestor_directories() {
    let h1 = "a".repeat(64);
    let h2 = "b".repeat(64);
    let h3 = "c".repeat(64);
    let manifest = format!(
        "# sigillum-spec-lock-v1\n# signers-namespace: sigillum-spec-lock\nsha256-c1:{h1}  specs/auth/jwt.spec.md\nsha256-c1:{h2}  ../escape.md\nsha256-c1:{h3}  SPEC.md\n"
    );
    let (paths, err) = parse_spec_lock_manifest_checked(&manifest);
    assert_eq!(paths, vec!["specs/auth/jwt.spec.md", "SPEC.md"]);
    assert!(err.is_some(), "escape line must be flagged as damaged");

    // Corrupt truncated JSON must yield 0 paths and damaged=true (`C1-CB-7`).
    let (bad_paths, bad_err) =
        parse_spec_lock_manifest_checked(r#"{"version": 1, "items": [{"id": "c1", "broken": "#);
    assert!(bad_paths.is_empty());
    assert!(bad_err.is_some());

    let dir = std::env::temp_dir().join(format!("mh-speclock-anc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::write(dir.join(SPEC_LOCK_MANIFEST), &manifest).unwrap();

    assert!(ancestor_of_locked(&dir, "specs").is_some());
    assert!(ancestor_of_locked(&dir, "specs/auth").is_some());
    assert!(ancestor_of_locked(&dir, ".sigillum").is_some());
    assert!(ancestor_of_locked(&dir, "src").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn detects_forbidden_human_gate_and_subagent_legatus_cmds() {
    assert!(
        forbidden_cli_reason("sigillum", &["spec-lock".into(), "init".into()], false).is_some()
    );
    assert!(forbidden_cli_reason(
        "sigillum",
        &["spec-lock".into(), "apply-unlock".into()],
        false
    )
    .is_some());
    assert!(
        forbidden_cli_reason("sigillum", &["spec-lock".into(), "verify".into()], false).is_none()
    );
    assert!(forbidden_cli_reason("adsertio", &["defer".into(), "--id".into()], false).is_some());
    assert!(forbidden_cli_reason("legatus", &["dispatch".into()], true).is_some());
    assert!(forbidden_cli_reason("legatus", &["dispatch".into()], false).is_none());
}
