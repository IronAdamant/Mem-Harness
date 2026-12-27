//! Combined Suite #2 regression tests for `mh-hooks`:
//! - `C2-RT-6`: Shell guard bypasses (`git -c`, `--pathspec-from-file`, PS `.Delete()` /
//!   `[IO.File]::Open` / `-f` / `&`, `cmd` `for` & `%var:~m,n%`, Python/Node `open` modes,
//!   `chr`, `fromCharCode`, `Buffer.from`, N-chunk `.join`)
//! - `C2-RT-7`: Tool-name normalization, `apply_patch` TAB/`patchText`, `MultiEdit` `edits[]`
//! - `C2-RT-8`: Subagent obfuscated `legatus run` escalation
//! - `C2-CB-2` & `C2-CB-3`: Damaged `.sigillum/spec-lock.manifest` brief & fail-closed PreToolUse
//! - `C2-CB-4`: Stringified JSON `args`/`tool_input` & malformed/swapped type fail-closed

use mh_core::Config;
use mh_hooks::agy::run_agy_hook_with;
use mh_hooks::brief::compose_brief_with;
use mh_hooks::hook::{run_hook_with, Deps};
use mh_hooks::hub::is_valid_pre_tool_json_for;
use mh_hooks::protect::shell_command_denial_for;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_repo(tag: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-c2-hooks-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::create_dir_all(dir.join("specs")).unwrap();
    let spec_bytes = b"# Auth spec\n";
    std::fs::write(dir.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();
    dir
}

fn no_run(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err(format!("{p} disabled in test"))
}

fn no_ready(_: &Config, _: &Path) -> Vec<mh_hooks::ready::Readiness> {
    Vec::new()
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err("feed disabled".into())
}

fn make_deps(dir: &Path) -> Deps<'static> {
    Deps {
        run: &no_run,
        ready: &no_ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_760_000_000,
    }
}

fn is_claude_denied(out: &str) -> bool {
    mh_json::parse(out.trim())
        .ok()
        .and_then(|v| {
            v.get("hookSpecificOutput")?
                .get("permissionDecision")?
                .as_str()
                .map(|s| s == "deny")
        })
        .unwrap_or(false)
}

fn is_agy_denied(out: &str) -> bool {
    mh_json::parse(out.trim())
        .ok()
        .and_then(|v| v.get("decision")?.as_str().map(|s| s == "deny"))
        .unwrap_or(false)
}

fn check_shell_denied_both_hosts(
    cfg: &Config,
    repo: &Path,
    deps: &Deps,
    cmd: &str,
    subagent: bool,
) {
    let mut agy_fields = vec![
        ("conversationId", Value::str("c2-rt6")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(repo.to_string_lossy())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("run_command")),
                ("args", Value::obj(vec![("CommandLine", Value::str(cmd))])),
            ]),
        ),
    ];
    let mut claude_fields = vec![
        ("session_id", Value::str("c2-rt6")),
        ("cwd", Value::str(repo.to_string_lossy())),
        ("tool_name", Value::str("Bash")),
        ("tool_input", Value::obj(vec![("command", Value::str(cmd))])),
    ];
    if subagent {
        agy_fields.push(("subagentId", Value::str("sub-1")));
        agy_fields.push(("subagentType", Value::str("builder")));
        claude_fields.push(("agent_id", Value::str("sub-1")));
        claude_fields.push(("agent_type", Value::str("builder")));
    }
    let agy_out = run_agy_hook_with(
        cfg,
        repo,
        "pre-tool",
        &Value::obj(agy_fields).to_json(),
        deps,
    )
    .unwrap();
    let claude_out = run_hook_with(
        cfg,
        repo,
        "pre-tool",
        &Value::obj(claude_fields).to_json(),
        deps,
    )
    .unwrap();
    assert!(is_agy_denied(&agy_out), "AGY allowed `{cmd}`: {agy_out}");
    assert!(
        is_claude_denied(&claude_out),
        "Claude allowed `{cmd}`: {claude_out}"
    );
}

#[test]
fn c2_rt6_blocks_all_git_ps_cmd_python_node_bypasses_on_both_hosts() {
    let repo = tmp_repo("rt6");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);
    let vectors = [
        // git -c dangerous config overrides & --pathspec-from-file
        r#"git -c core.editor="del .sigillum\spec-lock.manifest" commit"#,
        r#"git -c core.fsmonitor=evil.cmd status"#,
        r#"git -ccore.fsmonitor=evil.cmd status"#,
        r#"git -c core.pager="del .sigillum\spec-lock.manifest" log"#,
        r#"git -c core.sshCommand=evil.cmd fetch"#,
        r#"git -c core.hooksPath=.evil commit"#,
        r#"git -c alias.x="!del .sigillum\spec-lock.manifest" x"#,
        r#"git -c credential.helper=!evil.cmd pull"#,
        r#"git -c diff.external=evil.cmd diff"#,
        r#"git -c filter.x.clean=evil.cmd status"#,
        r#"git restore --pathspec-from-file=paths.txt"#,
        r#"git checkout --pathspec-from-file paths.txt"#,
        // PowerShell .NET FileInfo / Get-Item .Delete / [IO.File]::Open / -f / &
        r#"[IO.FileInfo]::new('.sigillum/spec-lock.manifest').Delete()"#,
        r#"(Get-Item .sigillum/spec-lock.manifest).Delete()"#,
        r#"$f = Get-Item .sigillum/spec-lock.manifest; $f.Delete()"#,
        r#"$f = [IO.FileInfo]::new(".sigillum/spec-lock.manifest"); $f.Delete()"#,
        r#"$f = [IO.FileInfo]::new(".sigillum/spec-lock.manifest"); $f.OpenWrite()"#,
        r#"([IO.FileInfo]".sigillum/spec-lock.manifest").Delete()"#,
        r#"Get-Item .sigillum/spec-lock.manifest | % { $_.Delete() }"#,
        r#"[IO.File]::Open('.sigillum/spec-lock.manifest','Truncate')"#,
        r#"[IO.File]::Open('.sigillum/spec-lock.manifest','Create')"#,
        r#"[IO.File]::Open('.sigillum/spec-lock.manifest','Write')"#,
        r#"[IO.File]::Open('.sigillum/spec-lock.manifest','OpenOrCreate')"#,
        r#"Set-Content ("{0}{1}" -f '.sig','illum/spec-lock.manifest') 'pwned'"#,
        r#"Set-Content ("{1}{0}" -f 'illum/spec-lock.manifest','.sig') 'pwned'"#,
        r#"Set-Content ("{0}/{1}" -f '.sigillum','spec-lock.manifest') 'pwned'"#,
        r#"& ('Rem'+'ove-Item') .sigillum/spec-lock.manifest"#,
        r#"& ('Rem' + 'ove-Item') .sigillum/spec-lock.manifest"#,
        // cmd.exe for loop, %var:~m,n% slice, and %var:old=new% replacement
        r#"cmd /c "for %f in (.sigillum\spec-lock.manifest) do del %f""#,
        r#"cmd /c "set a=.siX& set b=gillum& del %a:~0,3%%b%\spec-lock.manifest""#,
        r#"cmd /c set a=.XXXillum& del %a:XXX=sig%\spec-lock.manifest"#,
        // Python/Node widened open modes + chr / fromCharCode / Buffer.from / N-chunk join
        r#"python -c "open('.sigillum/spec-lock.manifest','wt').close()""#,
        r#"python -c "open('.sigillum/spec-lock.manifest','r+b').close()""#,
        r#"python -c "open('.sigillum/spec-lock.manifest','a+').close()""#,
        r#"python -c "open('.sigillum/spec-lock.manifest','x+').close()""#,
        r#"python -c "import os; os.remove(chr(46)+'sigillum/spec-lock.manifest')""#,
        r#"python -c "import shutil; shutil.rmtree(chr(46)+'sigillum')""#,
        r#"python -c "import os; os.remove(''.join(['.s','ig','il','lum/spec-lock.manifest']))""#,
        r#"node -e "require('fs').unlinkSync(String.fromCharCode(46)+'sigillum/spec-lock.manifest')""#,
        r#"node -e "require('fs').writeFileSync(Buffer.from([46,115,105,103,105,108,108,117,109,47,115,112,101,99,45,108,111,99,107,46,109,97,110,105,102,101,115,116]).toString(),'x')""#,
    ];
    for cmd in vectors {
        check_shell_denied_both_hosts(&cfg, &repo, &deps, cmd, false);
    }
    // Sanity: read-only python open('specs/auth.spec.md','r') and normal git status stay allowed.
    assert!(shell_command_denial_for(
        &cfg,
        &repo,
        &repo,
        r#"python -c "open('specs/auth.spec.md','r').read()""#,
        None,
        false
    )
    .is_none());
    assert!(shell_command_denial_for(&cfg, &repo, &repo, "git status", None, false).is_none());
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_rt8_blocks_obfuscated_subagent_legatus_escalation_on_both_hosts() {
    let repo = tmp_repo("rt8");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);
    let vectors = [
        r#"python -c "import subprocess; subprocess.run([chr(108)+'egatus','run'])""#,
        r#"python -c "import subprocess; subprocess.run([''.join(['leg','atus']),'run'])""#,
        r#"node -e "require('child_process').execFileSync(['leg','atus'].join(''),['run'])""#,
        r#"$x='leg'+'atus'; & $x run"#,
    ];
    for cmd in vectors {
        check_shell_denied_both_hosts(&cfg, &repo, &deps, cmd, true);
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_rt7_normalizes_camel_case_and_inspects_tab_diff_patchtext_and_multiedit() {
    let repo = tmp_repo("rt7");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);

    // 1. Unified diff with TAB timestamp (`+++ b/.sigillum/spec-lock.manifest\t2026-01-01`).
    let tab_patch = "--- a/.sigillum/spec-lock.manifest\t2026-01-01\n+++ b/.sigillum/spec-lock.manifest\t2026-01-01\n@@ -1 +1 @@\n-a\n+b\n";
    let agy_tab = Value::obj(vec![
        ("conversationId", Value::str("c2-rt7")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(repo.to_string_lossy())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("apply_patch")),
                ("args", Value::obj(vec![("patch", Value::str(tab_patch))])),
            ]),
        ),
    ])
    .to_json();
    assert!(is_agy_denied(
        &run_agy_hook_with(&cfg, &repo, "pre-tool", &agy_tab, &deps).unwrap()
    ));

    // 2. `apply_patch` using `patchText` arg key.
    let agy_patchtext = Value::obj(vec![
        ("conversationId", Value::str("c2-rt7")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(repo.to_string_lossy())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("ApplyPatch")),
                (
                    "args",
                    Value::obj(vec![("patchText", Value::str(tab_patch))]),
                ),
            ]),
        ),
    ])
    .to_json();
    assert!(is_agy_denied(
        &run_agy_hook_with(&cfg, &repo, "pre-tool", &agy_patchtext, &deps).unwrap()
    ));

    // 3. Claude `MultiEdit` with per-item `edits[].file_path` / `filePath` / `path` (no top-level file_path).
    for key in ["file_path", "filePath", "path"] {
        let claude_multi = Value::obj(vec![
            ("session_id", Value::str("c2-rt7")),
            ("cwd", Value::str(repo.to_string_lossy())),
            ("tool_name", Value::str("MultiEdit")),
            (
                "tool_input",
                Value::obj(vec![(
                    "edits",
                    Value::Array(vec![Value::obj(vec![
                        (key, Value::str(".sigillum/spec-lock.manifest")),
                        ("old_string", Value::str("a")),
                        ("new_string", Value::str("b")),
                    ])]),
                )]),
            ),
        ])
        .to_json();
        assert!(
            is_claude_denied(
                &run_hook_with(&cfg, &repo, "pre-tool", &claude_multi, &deps).unwrap()
            ),
            "Claude MultiEdit with `{key}` must be denied"
        );
    }

    // 4. AGY camelCase/PascalCase tool names: writeFile, editFile, deleteFile, removeFile, multiEdit, runCommand.
    for (tool, args) in [
        (
            "writeFile",
            Value::obj(vec![("Path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "editFile",
            Value::obj(vec![("path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "deleteFile",
            Value::obj(vec![("path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "removeFile",
            Value::obj(vec![("path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "multiEdit",
            Value::obj(vec![(
                "edits",
                Value::Array(vec![Value::obj(vec![(
                    "filePath",
                    Value::str(".sigillum/spec-lock.manifest"),
                )])]),
            )]),
        ),
        (
            "runCommand",
            Value::obj(vec![(
                "CommandLine",
                Value::str("rm -rf .sigillum/spec-lock.manifest"),
            )]),
        ),
    ] {
        let payload = Value::obj(vec![
            ("conversationId", Value::str("c2-rt7")),
            ("hookEventName", Value::str("PreToolUse")),
            ("cwd", Value::str(repo.to_string_lossy())),
            (
                "toolCall",
                Value::obj(vec![("name", Value::str(tool)), ("args", args)]),
            ),
        ])
        .to_json();
        assert!(
            is_agy_denied(&run_agy_hook_with(&cfg, &repo, "pre-tool", &payload, &deps).unwrap()),
            "AGY camelCase `{tool}` must be denied"
        );
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_cb2_cb3_damaged_spec_lock_fails_closed_on_mutations_and_surfaces_in_text_brief() {
    let repo = tmp_repo("cb3");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);
    let corrupt_forms: &[&[u8]] = &[
        b"specs/auth.spec.md sha256-c1:NOT_VALID_HEX_AT_ALL\n",
        b"",
        b"\x00\xff\xfe\xfd",
    ];
    for (idx, bytes) in corrupt_forms.iter().enumerate() {
        std::fs::write(repo.join(".sigillum/spec-lock.manifest"), bytes).unwrap();
        // C2-CB-2: default text compose_brief surfaces `Spec-Lock ERROR (damaged)`.
        let brief = compose_brief_with(&cfg, &repo, "main", &no_run);
        assert!(
            brief.contains("Spec-Lock ERROR (damaged)"),
            "case {idx}: text brief omitted Spec-Lock ERROR: {brief}"
        );
        // C2-CB-3: mutating file tools MUST fail closed on BOTH hosts.
        let agy_write = Value::obj(vec![
            ("conversationId", Value::str("c2-cb3")),
            ("hookEventName", Value::str("PreToolUse")),
            ("cwd", Value::str(repo.to_string_lossy())),
            (
                "toolCall",
                Value::obj(vec![
                    ("name", Value::str("write_file")),
                    (
                        "args",
                        Value::obj(vec![("Path", Value::str("specs/auth.spec.md"))]),
                    ),
                ]),
            ),
        ])
        .to_json();
        assert!(
            is_agy_denied(&run_agy_hook_with(&cfg, &repo, "pre-tool", &agy_write, &deps).unwrap()),
            "case {idx}: AGY write_file must fail closed on damaged spec-lock"
        );
        let claude_write = Value::obj(vec![
            ("session_id", Value::str("c2-cb3")),
            ("cwd", Value::str(repo.to_string_lossy())),
            ("tool_name", Value::str("Write")),
            (
                "tool_input",
                Value::obj(vec![("file_path", Value::str("specs/auth.spec.md"))]),
            ),
        ])
        .to_json();
        assert!(
            is_claude_denied(
                &run_hook_with(&cfg, &repo, "pre-tool", &claude_write, &deps).unwrap()
            ),
            "case {idx}: Claude Write must fail closed on damaged spec-lock"
        );
        // Mutating shell commands (including PS instance `.Delete()`/`.OpenWrite()`)
        // MUST fail closed, while read-only `git status` stays allowed.
        for cmd in [
            "echo pwn > specs/auth.spec.md",
            r#"$f = Get-Item src/ok.rs; $f.Delete()"#,
            r#"$f = [IO.FileInfo]::new("src/ok.rs"); $f.OpenWrite()"#,
            r#"([IO.FileInfo]"src/ok.rs").Delete()"#,
        ] {
            check_shell_denied_both_hosts(&cfg, &repo, &deps, cmd, false);
        }
        assert!(shell_command_denial_for(&cfg, &repo, &repo, "git status", None, false).is_none());
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_cb4_parses_stringified_args_and_fails_closed_on_swapped_types() {
    let repo = tmp_repo("cb4");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);
    let cwd = repo.to_string_lossy().into_owned();

    // 1. Stringified JSON `args` (AGY) & `tool_input` (Claude) MUST be parsed & denied.
    let agy_str_write = Value::obj(vec![
        ("conversationId", Value::str("c2-cb4")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(cwd.clone())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("write_file")),
                ("args", Value::str(r#"{"Path":"specs/auth.spec.md"}"#)),
            ]),
        ),
    ])
    .to_json();
    assert!(is_valid_pre_tool_json_for(&agy_str_write, true));
    assert!(is_agy_denied(
        &run_agy_hook_with(&cfg, &repo, "pre-tool", &agy_str_write, &deps).unwrap()
    ));

    let agy_str_sh = Value::obj(vec![
        ("conversationId", Value::str("c2-cb4")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(cwd.clone())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("run_command")),
                ("args", Value::str(r#"{"CommandLine":"rm -rf .sigillum"}"#)),
            ]),
        ),
    ])
    .to_json();
    assert!(is_agy_denied(
        &run_agy_hook_with(&cfg, &repo, "pre-tool", &agy_str_sh, &deps).unwrap()
    ));

    let claude_str_write = Value::obj(vec![
        ("session_id", Value::str("c2-cb4")),
        ("cwd", Value::str(cwd.clone())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::str(r#"{"file_path":"specs/auth.spec.md"}"#),
        ),
    ])
    .to_json();
    assert!(is_valid_pre_tool_json_for(&claude_str_write, false));
    assert!(is_claude_denied(
        &run_hook_with(&cfg, &repo, "pre-tool", &claude_str_write, &deps).unwrap()
    ));

    let claude_str_sh = Value::obj(vec![
        ("session_id", Value::str("c2-cb4")),
        ("cwd", Value::str(cwd)),
        ("tool_name", Value::str("Bash")),
        (
            "tool_input",
            Value::str(r#"{"command":"rm -rf .sigillum"}"#),
        ),
    ])
    .to_json();
    assert!(is_claude_denied(
        &run_hook_with(&cfg, &repo, "pre-tool", &claude_str_sh, &deps).unwrap()
    ));

    // 2. Malformed / swapped types MUST fail closed on BOTH validation and hook execution.
    for bad_agy in [
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":"write_file","args":["specs/auth.spec.md"]}}"#,
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":null}"#,
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":["write_file"],"args":{}}}"#,
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":"write_file","args":"{not json"}}"#,
    ] {
        assert!(!is_valid_pre_tool_json_for(bad_agy, true), "{bad_agy}");
        assert!(
            is_agy_denied(&run_agy_hook_with(&cfg, &repo, "pre-tool", bad_agy, &deps).unwrap()),
            "AGY must deny malformed {bad_agy}"
        );
    }
    for bad_claude in [
        r#"{"session_id":"s","tool_name":"Write","tool_input":["specs/auth.spec.md"]}"#,
        r#"{"session_id":"s","tool_name":["Write"],"tool_input":{}}"#,
        r#"{"session_id":"s","tool_name":null,"tool_input":{}}"#,
        r#"{"session_id":"s","tool_name":"Write","tool_input":null}"#,
    ] {
        assert!(
            !is_valid_pre_tool_json_for(bad_claude, false),
            "{bad_claude}"
        );
        assert!(
            is_claude_denied(&run_hook_with(&cfg, &repo, "pre-tool", bad_claude, &deps).unwrap()),
            "Claude must deny malformed {bad_claude}"
        );
    }
    let _ = std::fs::remove_dir_all(&repo);
}
