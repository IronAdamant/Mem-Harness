use super::*;
use std::cell::RefCell;

#[test]
fn extracts_live_chisel_result_items_and_guards_test_ids() {
    let wrapped = mh_json::parse(
        r#"{"result":{"items":[{"test_id":"tests/a.rs::test_alpha","score":0.9}],"guards":[{"test_id":"tests/g.rs::test_guard"}]}}"#,
    )
    .unwrap();
    assert_eq!(
        extract_impacted_tests(&wrapped),
        vec!["tests/a.rs::test_alpha", "tests/g.rs::test_guard"]
    );

    let top = mh_json::parse(
        r#"{"items":[{"test_id":"tests/b.rs::test_beta"}],"guards":[{"test_id":"tests/b.rs::test_beta"},{"test_id":"tests/c.rs::test_gamma"}]}"#,
    )
    .unwrap();
    assert_eq!(
        extract_impacted_tests(&top),
        vec!["tests/b.rs::test_beta", "tests/c.rs::test_gamma"]
    );
}

#[test]
fn verify_diff_uses_real_adsertio_certum_and_bilanx_contracts() {
    let seen: RefCell<Vec<(String, Value)>> = RefCell::new(Vec::new());
    let invoker = |tool: &str, args: Value| {
        seen.borrow_mut().push((tool.to_string(), args));
        match tool {
            "chisel_diff_impact" => CallOutcome::Ok(
                mh_json::parse(r#"{"result":{"items":[{"test_id":"tests/x.rs::test_x"}]}}"#)
                    .unwrap(),
            ),
            _ => CallOutcome::Ok(Value::obj(vec![("ok", Value::Bool(true))])),
        }
    };
    let res = run(
        &mh_json::parse(r#"{"base_ref":"main","include_bench":true}"#).unwrap(),
        None,
        false,
        &invoker,
    )
    .unwrap();
    assert_eq!(
        res.get("chained_impacted_tests")
            .and_then(Value::as_array)
            .unwrap()
            .first()
            .and_then(Value::as_str),
        Some("tests/x.rs::test_x")
    );
    let calls = seen.borrow();
    assert!(calls
        .iter()
        .any(|(t, a)| t == "adsertio_view"
            && a.get("compact").and_then(Value::as_bool) == Some(true)));
    assert!(calls
        .iter()
        .any(|(t, a)| t == "certum_verify_diff"
            && a.get("base").and_then(Value::as_str) == Some("main")));
    assert!(calls.iter().any(|(t, _)| t == "bilanx_ready"));
    assert!(!calls
        .iter()
        .any(|(t, _)| t == "adsertio_claims" || t == "bilanx_compare"));
    drop(calls);

    // Verbose propagation (`C1-E2E-13`) and untruncated errors (`C1-CB-8`).
    seen.borrow_mut().clear();
    let _ = run(
        &mh_json::parse(
            r#"{"base_ref":"HEAD~1","verbose":true,"ref_cmd":"./ref","target_cmd":"./target","compare":"text-lf"}"#,
        )
        .unwrap(),
        None,
        false,
        &invoker,
    )
    .unwrap();
    let vcalls = seen.borrow();
    assert!(vcalls.iter().any(|(t, a)| t == "probatio_mutate_diff"
        && a.get("verbose").and_then(Value::as_bool) == Some(true)));
    assert!(vcalls
        .iter()
        .any(|(t, a)| t == "adsertio_view"
            && a.get("compact").and_then(Value::as_bool) == Some(false)));
    assert!(vcalls.iter().any(|(t, a)| t == "bilanx_replay"
        && a.get("ref_cmd").and_then(Value::as_str) == Some("./ref")
        && a.get("target_cmd").and_then(Value::as_str) == Some("./target")
        && a.get("compare").and_then(Value::as_str) == Some("text-lf")));
}

#[test]
fn verify_diff_falls_back_to_head_on_single_commit_repo_when_base_ref_omitted() {
    use std::process::Command;

    let dir = std::env::temp_dir().join(format!(
        "mh-verify-diff-single-commit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let git_run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_run(&["init", "-q"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git_run(&["add", "a.txt"]);
    git_run(&["commit", "-q", "-m", "initial"]);

    let root_str = dir.to_string_lossy().into_owned();
    let seen: RefCell<Vec<(String, Value)>> = RefCell::new(Vec::new());
    let invoker = |tool: &str, args: Value| {
        seen.borrow_mut().push((tool.to_string(), args));
        CallOutcome::Ok(Value::obj(vec![("ok", Value::Bool(true))]))
    };

    // Single commit: omitted `base_ref` falls back to `"HEAD"`, and `probatio_mutate_diff`
    // receives `since: "HEAD"` (NEVER empty `"HEAD...HEAD"`).
    let res = run(&Value::obj(vec![]), Some(&root_str), false, &invoker).unwrap();
    assert_eq!(res.get("base_ref").and_then(Value::as_str), Some("HEAD"));
    {
        let calls = seen.borrow();
        assert!(calls.iter().any(|(t, a)| t == "chisel_diff_impact"
            && a.get("ref").and_then(Value::as_str) == Some("HEAD")));
        assert!(calls.iter().any(|(t, a)| t == "probatio_mutate_diff"
            && a.get("since").and_then(Value::as_str) == Some("HEAD")));
        assert!(calls.iter().any(|(t, a)| t == "certum_verify_diff"
            && a.get("base").and_then(Value::as_str) == Some("HEAD")));
    }

    // Second commit: omitted `base_ref` resolves back to `"HEAD~1"` and passes `"HEAD~1...HEAD"`.
    seen.borrow_mut().clear();
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    git_run(&["add", "a.txt"]);
    git_run(&["commit", "-q", "-m", "second"]);

    let res2 = run(&Value::obj(vec![]), Some(&root_str), false, &invoker).unwrap();
    assert_eq!(res2.get("base_ref").and_then(Value::as_str), Some("HEAD~1"));
    {
        let calls = seen.borrow();
        assert!(calls.iter().any(|(t, a)| t == "chisel_diff_impact"
            && a.get("ref").and_then(Value::as_str) == Some("HEAD~1")));
        assert!(calls.iter().any(|(t, a)| t == "probatio_mutate_diff"
            && a.get("since").and_then(Value::as_str) == Some("HEAD~1...HEAD")));
    }

    let _ = std::fs::remove_dir_all(&dir);
}
