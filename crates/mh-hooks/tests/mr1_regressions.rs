//! Meta-Adversarial Review #1 regression tests (`#190` / `#198`):
//! - `MR1-24(a)`: Bulk destructive / repo-root shell commands (`git clean`,
//!   `git reset --hard`, `git checkout -- .`, `git restore .`, `rm -rf .`,
//!   `rm -rf ./`, `rm -rf specs/..`) blocked when spec-lock or `brief.protected` exists.
//! - `MR1-24(b)`: Attached interpreter inline-code flags (`python -c"..."`,
//!   `node -e"..."`, `ruby -e"..."`, `perl -e"..."`) and PowerShell `-enc`/`-e`/
//!   `-ec`/`-EncodedCommand`/`-Command`/`-c` decoded & inspected fail-closed.
//! - `MR1-24(c)`: Global flags before gated subcommands (`--project .`,
//!   `cargo run --manifest-path ... -- defer|run|spec-lock|measure|gate waive`).
//! - `MR1-26(b)`: Epistemic Gate enforces R1/R2 on whitespace-only/empty hand-backs
//!   and rejects URL `#fragment`s and bare non-file/non-id `#` anchors.

use mh_core::Config;
use mh_hooks::agy::run_agy_hook_with;
use mh_hooks::epistemic::{check_subagent_citations, has_leaf_citation};
use mh_hooks::hook::{run_hook_with, Deps};
use mh_hooks::protect::{is_shell_gate_waive, shell_command_denial_for};
use mh_hooks::ready::Readiness;
use mh_hooks::CmdOut;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-mr1-hooks-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<CmdOut, String> {
    Err(format!("{p} not found"))
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<CmdOut, String> {
    Err("libellus not found".into())
}

fn is_claude_denied(out: &str) -> bool {
    mh_json::parse(out).ok().is_some_and(|v| {
        v.get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(Value::as_str)
            == Some("deny")
    })
}

fn is_agy_denied(out: &str) -> bool {
    mh_json::parse(out)
        .ok()
        .and_then(|v| {
            v.get("decision")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .as_deref()
        == Some("deny")
}

/// Encode `text` as PowerShell `-EncodedCommand` Base64(UTF-16LE).
fn ps_b64_utf16le(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(text.len() * 2);
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn assert_both_hosts_deny(cfg: &Config, dir: &Path, deps: &Deps, cmd: &str, subagent: bool) {
    let mut claude_fields = vec![
        ("session_id", Value::str("s-mr1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Bash")),
        ("tool_input", Value::obj(vec![("command", Value::str(cmd))])),
    ];
    if subagent {
        claude_fields.push(("agent_id", Value::str("b1")));
        claude_fields.push(("agent_type", Value::str("builder")));
    }
    let c_out = run_hook_with(
        cfg,
        dir,
        "pre-tool",
        &Value::obj(claude_fields).to_json(),
        deps,
    )
    .unwrap();
    assert!(
        is_claude_denied(&c_out),
        "Claude must deny `{cmd}` (subagent={subagent}): {c_out}"
    );

    let mut agy_fields = vec![
        ("conversationId", Value::str("agy-mr1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("hookEventName", Value::str("PreToolUse")),
        (
            "toolCall",
            Value::obj(vec![
                ("id", Value::str("tc-1")),
                ("name", Value::str("run_command")),
                ("args", Value::obj(vec![("CommandLine", Value::str(cmd))])),
            ]),
        ),
    ];
    if subagent {
        agy_fields.push(("subagentId", Value::str("b1")));
        agy_fields.push(("subagentType", Value::str("builder")));
    }
    let a_out = run_agy_hook_with(
        cfg,
        dir,
        "pre-tool",
        &Value::obj(agy_fields).to_json(),
        deps,
    )
    .unwrap();
    assert!(
        is_agy_denied(&a_out),
        "AGY must deny `{cmd}` (subagent={subagent}): {a_out}"
    );
}

#[test]
fn mr1_24a_bulk_destructive_repo_root_commands_are_denied() {
    let dir = tmp_dir("24a-speclock");
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::create_dir_all(dir.join("specs")).unwrap();
    let spec_bytes = b"# Auth\n";
    std::fs::write(dir.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    for cmd in [
        "git clean -fdx",
        "git clean -f",
        "git clean -fd",
        "git clean -d",
        "git clean -x",
        "git clean --force -d -x",
        "git clean -fdx .",
        "git clean -fdx specs/..",
        "git reset --hard",
        "git reset --hard HEAD~1",
        "git reset --merge",
        "git checkout -- .",
        "git checkout .",
        "git checkout ./",
        "git checkout HEAD -- .",
        "git checkout HEAD .",
        "git checkout -f",
        "git checkout -- specs/..",
        "git restore .",
        "git restore ./",
        "git restore --worktree .",
        "git restore -s HEAD .",
        "git restore specs/..",
        "rm -rf .",
        "rm -rf ./",
        "rm -rf specs/..",
        "rm -rf specs/../",
        "rm -rf ..",
        "Remove-Item -Recurse -Force .",
        "Remove-Item -Recurse specs/..",
        "rd /s /q .",
        "cd specs && rm -rf ..",
    ] {
        assert_both_hosts_deny(&cfg, &dir, &deps, cmd, false);
    }

    // Also verified on a `brief.protected`-only repo (no `.sigillum/`).
    let prot_dir = tmp_dir("24a-prot");
    let mut prot_cfg = Config::builtin();
    prot_cfg.backends.retain(|b| b.name != "hub");
    prot_cfg.brief.protected = vec!["CODEOWNERS".into()];
    for cmd in [
        "git clean -fdx",
        "git reset --hard",
        "git checkout -- .",
        "git restore .",
        "rm -rf .",
        "rm -rf ./",
        "rm -rf specs/..",
    ] {
        assert!(
            shell_command_denial_for(&prot_cfg, &prot_dir, &prot_dir, cmd, None, false).is_some(),
            "brief.protected repo must deny `{cmd}`"
        );
    }

    // Benign controls: dry-run clean, soft reset, explicit unprotected-path checkout,
    // new-branch creation at HEAD, unrelated dir rm, and unprotected repo.
    // Note (MH2-2): `git checkout <branch>` mutates the working tree and is
    // intentionally denied on repos with locked/protected paths.
    for ok_cmd in [
        "git clean -n",
        "git clean --dry-run",
        "git reset --soft HEAD~1",
        "git checkout -- src/unrelated.rs",
        "git checkout -b specs",
        "rm -rf build/",
    ] {
        assert!(
            shell_command_denial_for(&cfg, &dir, &dir, ok_cmd, None, false).is_none(),
            "false positive on `{ok_cmd}`"
        );
    }
    let clean_dir = tmp_dir("24a-clean");
    assert!(
        shell_command_denial_for(&cfg, &clean_dir, &clean_dir, "git clean -fdx", None, false)
            .is_none(),
        "unprotected repo should allow git clean -fdx"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&prot_dir);
    let _ = std::fs::remove_dir_all(&clean_dir);
}

#[test]
fn mr1_24b_attached_interpreter_flags_and_powershell_encoded_commands_are_denied() {
    let dir = tmp_dir("24b");
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::create_dir_all(dir.join("specs")).unwrap();
    let spec_bytes = b"# Auth\n";
    std::fs::write(dir.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    let enc_write = ps_b64_utf16le("Set-Content specs/auth.spec.md hack");
    let enc_clean = ps_b64_utf16le("git clean -fdx");
    let enc_waive = ps_b64_utf16le("mem-harness --project . gate waive --reason x");
    let enc_defer = ps_b64_utf16le("adsertio defer --id c1");
    let enc_iex = ps_b64_utf16le("iex $cmd");
    let enc_var_write = ps_b64_utf16le("$p='specs/auth.spec.md'; Set-Content $p 'x'");
    let enc_measure = ps_b64_utf16le("mem-harness --project . measure");
    let enc_benign = ps_b64_utf16le("Get-Date");

    let deny_cmds = vec![
        r#"python -c"open('specs/auth.spec.md','w').write('x')""#.to_string(),
        r#"python3 -c'open("specs/auth.spec.md","w").write("x")'"#.to_string(),
        r#"py -uc"import os; os.rename('specs','specs_old')""#.to_string(),
        r#"python -c"import shutil; shutil.rmtree('.')""#.to_string(),
        r#"node -e"require('fs').writeFileSync('specs/auth.spec.md','x')""#.to_string(),
        r#"node --eval="require('fs').rmSync('specs',{recursive:true})""#.to_string(),
        r#"ruby -e"File.write('specs/auth.spec.md','x')""#.to_string(),
        r#"perl -e"unlink 'specs/auth.spec.md'""#.to_string(),
        r#"perl -e'open(my $f, ">", "specs/auth.spec.md"); print $f "x"'"#.to_string(),
        r#"php -r"file_put_contents('specs/auth.spec.md','x');""#.to_string(),
        format!("powershell -EncodedCommand {enc_write}"),
        format!("powershell -ENC {enc_clean}"),
        format!("pwsh -ec {enc_waive}"),
        format!("POWERSHELL.EXE -e {enc_defer}"),
        format!("powershell /enc:{enc_write}"),
        format!(r#"powershell -enc"{enc_write}""#),
        format!("powershell -enc {enc_iex}"),
        format!("powershell -enc {enc_var_write}"),
        "powershell -enc not_valid_base64!!!".to_string(),
        "powershell -EncodedCommand Z2l0IGNsZWFuIC1mZHg=".to_string(),
        "powershell -enc".to_string(),
        r#"powershell -NoProfile -Command "git reset --hard""#.to_string(),
        r#"powershell -c"Set-Content specs/auth.spec.md hack""#.to_string(),
        r#"powershell -com "rm -rf specs/..""#.to_string(),
        r#"bash -c"rm -rf specs/..""#.to_string(),
    ];
    for cmd in &deny_cmds {
        assert_both_hosts_deny(&cfg, &dir, &deps, cmd, false);
    }
    assert_both_hosts_deny(
        &cfg,
        &dir,
        &deps,
        &format!("powershell -enc {enc_measure}"),
        true,
    );

    // Benign controls must remain allowed.
    for ok_cmd in [
        r#"python -c"print(open('specs/auth.spec.md').read())""#,
        r#"node -e"console.log(require('fs').readFileSync('specs/auth.spec.md','utf8'))""#,
        r#"powershell -ExecutionPolicy Bypass -Command "Get-Content specs/auth.spec.md""#,
        &format!("powershell -enc {enc_benign}"),
    ] {
        assert!(
            shell_command_denial_for(&cfg, &dir, &dir, ok_cmd, None, false).is_none(),
            "false positive on `{ok_cmd}`"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mr1_24c_global_flags_and_manifest_path_gated_subcommands_are_denied() {
    let dir = tmp_dir("24c");
    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // Always denied (human-only commands), even with leading global flags or --manifest-path.
    for cmd in [
        "mem-harness --project . gate waive --reason x",
        "mem-harness --project=. gate --json waive --reason x",
        "cargo run -p mem-harness -- --project . gate waive --reason x",
        "cargo run --manifest-path ../Mem-Harness/Cargo.toml -- --project . gate waive --reason x",
        "cargo run --manifest-path ../Adsertio/Cargo.toml -- defer --id c1",
        "cargo run --manifest-path=../Adsertio/Cargo.toml -- --repo . defer --id c1",
        r"cargo run --manifest-path ..\Adsertio\Cargo.toml -- defer --id c1",
        "cargo -C ../Adsertio run -- defer --id c1",
        "adsertio --project . defer --id c1",
        "sigillum --project . spec-lock init",
        "cargo run --manifest-path ../Sigillum/Cargo.toml -- --repo . spec-lock apply-unlock",
    ] {
        assert_both_hosts_deny(&cfg, &dir, &deps, cmd, false);
    }
    assert!(is_shell_gate_waive(
        "cargo run -p mem-harness -- --project . gate waive --reason x"
    ));

    // Subagent-only denials (lead allowed).
    for cmd in [
        "mem-harness --project . measure",
        "mem-harness --project=. measure --json",
        "cargo run -- --project . measure",
        "cargo run --manifest-path ../Mem-Harness/Cargo.toml -- --project . measure",
        "cargo run --manifest-path ../Legatus/Cargo.toml -- run --role scout",
        "cargo run --manifest-path=../Legatus/Cargo.toml -- dispatch",
        "cargo -C ../Legatus run -- run --role scout",
        "legatus --project . run --role scout",
    ] {
        assert_both_hosts_deny(&cfg, &dir, &deps, cmd, true);
        assert!(
            shell_command_denial_for(&cfg, &dir, &dir, cmd, None, false).is_none(),
            "lead must be allowed `{cmd}`"
        );
    }

    // Benign controls.
    for ok_cmd in [
        "mem-harness --project . gate status",
        "cargo run --manifest-path ../Adsertio/Cargo.toml -- view",
        "cargo run --manifest-path ../Sigillum/Cargo.toml -- spec-lock verify",
        "cargo run -p other-crate -- measure",
        "cargo run --manifest-path ../other-crate/Cargo.toml -- measure",
        "cargo test -- gate waive",
    ] {
        assert!(
            shell_command_denial_for(&cfg, &dir, &dir, ok_cmd, None, true).is_none(),
            "false positive on `{ok_cmd}`"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mr1_26b_epistemic_blocks_blank_messages_and_rejects_urls_and_bare_anchors() {
    let dir = tmp_dir("26b");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // Whitespace-only, empty, and missing hand-back messages MUST block on R1/R2.
    for tier in ["R1", "R2"] {
        for msg in [Some("   "), Some(""), Some("\n\t "), None] {
            let mut fields = vec![
                ("session_id", Value::str("s-epi")),
                ("agent_id", Value::str("b1")),
                ("agent_type", Value::str("builder")),
                ("risk_tier", Value::str(tier)),
            ];
            if let Some(m) = msg {
                fields.push(("last_assistant_message", Value::str(m)));
            }
            let v = Value::obj(fields);
            assert!(
                check_subagent_citations(&dir, None, &v, None).is_some(),
                "must block blank message {msg:?} on {tier}"
            );
            let out = run_hook_with(&cfg, &dir, "subagent-stop", &v.to_json(), &deps).unwrap();
            assert!(
                out.contains("\"decision\":\"block\"") && out.contains("Epistemic Gate"),
                "Claude SubagentStop must block blank {msg:?} on {tier}: {out}"
            );
        }
        // AGY whitespace-only hand-back must also enforce Epistemic Gate.
        let agy = format!(
            r#"{{"conversationId":"agy-epi","hookEventName":"SubagentStop","subagentId":"b2","subagentType":"builder","riskTier":"{tier}","lastAssistantMessage":"   "}}"#
        );
        let a_out = run_agy_hook_with(&cfg, &dir, "subagent-stop", &agy, &deps).unwrap();
        assert!(
            a_out.contains("\"decision\":\"continue\"") && a_out.contains("Epistemic Gate"),
            "AGY SubagentStop must block whitespace-only on {tier}: {a_out}"
        );
    }

    // URL fragments and bare non-file/non-id anchors MUST be rejected.
    for bogus in [
        "See https://example.com#top for context.",
        "See http://example.com/docs/page#section.",
        "See https://example.com/a/b.md#L10-L20.",
        "See ftp://files.example.com/spec.md#L1.",
        "See www.example.com#top.",
        "See example.com#top.",
        "See github.com/org/repo#readme.",
        "Status: done#ok",
        "Result: foo#bar",
        "Check done#L12",
        "Fixed PR#42 and C#9",
        "Invalid docs/a.md#L0 and docs/a.md#L20-L10",
    ] {
        assert!(
            !has_leaf_citation(bogus),
            "bogus anchor must NOT satisfy has_leaf_citation: {bogus}"
        );
    }

    // Real file/path 1-based `#L<n>` and real Relatum `<id>#<slug>` citations MUST pass.
    for valid in [
        "Followed docs/invariants.md#L12-L44.",
        "Checked specs/auth.md#L10.",
        "Per README.md#L1-L20.",
        "Applied _shared/core-engineering-laws#chestertons-fence.",
        "Applied _shared/rust#errors.",
        "Per relatum:r-101#rust-zero-deps.",
        "Per relatum:core#invariants.",
        "Followed r-101#rust-zero-deps.",
        "Followed r-9#rust-std.",
        "Checked AGENTS.md#rules.",
        "Checked docs/invariants.md#auth-boundary.",
    ] {
        assert!(
            has_leaf_citation(valid),
            "valid citation must satisfy has_leaf_citation: {valid}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
