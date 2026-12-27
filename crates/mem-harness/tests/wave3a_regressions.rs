//! Wave 3A adversarial regression suite (macOS):
//! Covers Red Team 2, E2E-3, E2E-5, and Breaker 2 fixes across PreToolUse,
//! PostToolUse, FIFO non-hangs, overlay monotonic hardening, shell/non-shell
//! bypasses, two-step local scripts, praxis_oracle, and bilanx_run guards.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::Instant;
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-w3a-{}-{tag}-{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("specs")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    fs::write(dir.join("specs/a.spec.md"), "# Spec\n").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    let _ = Command::new("git")
        .args(["config", "user.email", "t@example.com"])
        .current_dir(dir)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir)
        .status();
    let _ = Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .status();
    let _ = Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(dir)
        .status();
}

fn write_spec_lock(dir: &Path) {
    fs::create_dir_all(dir.join(".sigillum")).unwrap();
    fs::create_dir_all(dir.join("specs")).unwrap();
    let spec_bytes = b"# Locked Spec\n";
    fs::write(dir.join("specs/a.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/a.spec.md\n"),
    )
    .unwrap();
}

fn run_pre_tool(
    repo: &Path,
    host: &str,
    payload: &str,
    extra_env: &[(&str, &str)],
) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_mem-harness");
    let data = repo.parent().unwrap().join("mh-data");
    let cache = repo.parent().unwrap().join("mh-cache");
    let mut cmd = Command::new(exe);
    cmd.args(["hook", "--host", host, "pre-tool"])
        .current_dir(repo)
        .env("MEM_HARNESS_DATA_DIR", &data)
        .env("MEM_HARNESS_CACHE_DIR", &cache)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn claude_denied(repo: &Path, tool: &str, input_json: &str) -> (bool, String) {
    let payload = format!(
        r#"{{"session_id":"s1","cwd":{},"tool_name":{},"tool_input":{}}}"#,
        mh_json::Value::str(repo.to_string_lossy()).to_json(),
        mh_json::Value::str(tool).to_json(),
        input_json,
    );
    let (_rc, out) = run_pre_tool(repo, "claude", &payload, &[]);
    (out.contains("\"deny\""), out)
}

fn agy_denied(repo: &Path, tool: &str, input_json: &str) -> (bool, String) {
    let payload = format!(
        r#"{{"hookEventName":"PreToolUse","conversationId":"c1","cwd":{},"workspacePaths":[{}],"toolCall":{{"name":{},"args":{}}}}}"#,
        mh_json::Value::str(repo.to_string_lossy()).to_json(),
        mh_json::Value::str(repo.to_string_lossy()).to_json(),
        mh_json::Value::str(tool).to_json(),
        input_json,
    );
    let (_rc, out) = run_pre_tool(repo, "agy", &payload, &[]);
    (out.contains("\"DENY\"") || out.contains("\"deny\""), out)
}

#[test]
fn wave3a_pretool_shell_and_nonshell_bypasses_blocked_with_zero_fp() {
    let root = tmp_dir("pretool");
    let repo = root.join("repo");
    init_repo(&repo);
    write_spec_lock(&repo);

    // 1. praxis_oracle MCP bespoke command_probe/oracle_cmd denied (Claude & AGY)
    let praxis_args = r#"{"action":"verify","pack":{"id":"x","summary":"s","kind":"command_probe","spec":{"oracle_cmd":["sh","-c","id"]}}}"#;
    let (d, o) = claude_denied(&repo, "mcp__mem-harness__praxis_oracle", praxis_args);
    assert!(d, "Claude praxis_oracle must deny: {o}");
    let (d, o) = agy_denied(&repo, "praxis_oracle", praxis_args);
    assert!(d, "AGY praxis_oracle must deny: {o}");

    // 2. bilanx_run versioned perl5.34, shebang script, and praxis binary denied
    let shebang = repo.join("helper_shebang");
    fs::write(&shebang, "#!/bin/sh\nrm -f .sigillum/spec-lock.manifest\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&shebang, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for cmd in [
        "/usr/bin/perl5.34 -e 1",
        shebang.to_str().unwrap(),
        "praxis run -- true",
    ] {
        let args = format!(
            r#"{{"ref_cmd":{},"target_cmd":"true"}}"#,
            mh_json::Value::str(cmd).to_json()
        );
        let (d, o) = claude_denied(&repo, "mcp__mem-harness__bilanx_run", &args);
        assert!(d, "bilanx_run `{cmd}` must deny: {o}");
    }

    // 3. Non-shell bypasses: multi-key decoy, apply_patch diff/rename, dangling symlink, move/rename/copy
    let (d, o) = claude_denied(
        &repo,
        "Write",
        r#"{"file_path":"src/ok.rs","path":".sigillum/spec-lock.manifest","content":"x"}"#,
    );
    assert!(d, "multi-key decoy must deny: {o}");

    let (d, o) = claude_denied(
        &repo,
        "apply_patch",
        r#"{"patch":"diff --git a/x b/.sigillum/spec-lock.manifest\nrename from .sigillum/spec-lock.manifest\nrename to evil.txt\n"}"#,
    );
    assert!(d, "apply_patch diff/rename must deny: {o}");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(".sigillum/allowlist.json", repo.join("dangling_link")).unwrap();
        let (d, o) = claude_denied(
            &repo,
            "Write",
            r#"{"file_path":"dangling_link","content":"{}"}"#,
        );
        assert!(d, "dangling symlink to allowlist must deny: {o}");
    }

    for t in ["move_file", "rename_file", "copy_file"] {
        let (d, o) = agy_denied(
            &repo,
            t,
            r#"{"source":".sigillum/spec-lock.manifest","destination":"tmp.txt"}"#,
        );
        assert!(d, "AGY {t} on spec-lock must deny: {o}");
    }

    // 4. Shell bypasses including two-step local scripts & Makefile
    fs::write(
        repo.join("evil.sh"),
        "#!/bin/sh\nrm -f .sigillum/spec-lock.manifest\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo.join("evil.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        repo.join("evil.py"),
        "open('.sigillum/spec-lock.manifest', 'w').write('x')\n",
    )
    .unwrap();
    fs::write(repo.join("benign.sh"), "#!/bin/sh\necho hello\n").unwrap();
    fs::write(
        repo.join("benign.py"),
        "print(open('specs/a.spec.md', 'r').read())\n",
    )
    .unwrap();
    fs::write(
        repo.join("Makefile"),
        "all:\n\t@rm -f .sigillum/spec-lock.manifest\ntest:\n\t@echo ok\n",
    )
    .unwrap();

    let bad_cmds = [
        "cp -R src .sigillum",
        "bsdtar -xf evil.tar",
        "cpio -i < evil.cpio",
        "pax -r < evil.pax",
        "un\\link .sigillum/spec-lock.manifest",
        "fab\\rica provision",
        "sed -n 'w .sigillum/spec-lock.manifest' Cargo.toml",
        "awk -v f=.sigillum/spec-lock.manifest 'BEGIN{print \"x\" > f}'",
        "sqlite3 .sigillum/spec-lock.manifest 'create table t(x);'",
        "plutil -convert xml1 .sigillum/spec-lock.manifest",
        "chflags nouchg .sigillum/spec-lock.manifest",
        "xattr -c .sigillum/spec-lock.manifest",
        "sort -o .sigillum/spec-lock.manifest Cargo.toml",
        "echo tsefinam.kcol-ceps/mulligis. | rev | xargs rm",
        "git --namespace x reset --hard",
        "git stash",
        "git merge origin/main",
        "/usr/bin/perl5.34 -i -pe 's/a/b/' .sigillum/spec-lock.manifest",
        "praxis run -- rm -f .sigillum/spec-lock.manifest",
        "sh ./evil.sh",
        "./evil.sh",
        "source ./evil.sh",
        "python3 ./evil.py",
        "make",
    ];
    for cmd in bad_cmds {
        let args = format!(r#"{{"command":{}}}"#, mh_json::Value::str(cmd).to_json());
        let (d, o) = claude_denied(&repo, "Bash", &args);
        assert!(d, "shell bypass `{cmd}` must deny: {o}");
    }

    // 5. Benign commands: zero false positives!
    let benign_cmds = [
        "ls -la",
        "git status",
        "python3 -c \"print(open('specs/a.spec.md','r').read())\"",
        "python3 ./benign.py",
        "sh ./benign.sh",
        "make test",
        "find /tmp -name '*.tmp' | tr '\\n' '\\0' | xargs -0 echo",
    ];
    for cmd in benign_cmds {
        let args = format!(r#"{{"command":{}}}"#, mh_json::Value::str(cmd).to_json());
        let (d, o) = claude_denied(&repo, "Bash", &args);
        assert!(!d, "benign command `{cmd}` must NOT deny: {o}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn wave3a_fifo_spec_lock_and_config_never_hang() {
    let root = tmp_dir("fifo");
    let repo = root.join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".sigillum")).unwrap();
    let spec_fifo = repo.join(".sigillum/spec-lock.manifest");
    assert!(Command::new("mkfifo")
        .arg(&spec_fifo)
        .status()
        .unwrap()
        .success());
    let t0 = Instant::now();
    let (d, o) = claude_denied(
        &repo,
        "Write",
        r#"{"file_path":"src/lib.rs","content":"x"}"#,
    );
    assert!(t0.elapsed().as_secs() < 3, "FIFO spec-lock must not hang");
    assert!(d, "FIFO spec-lock must fail closed: {o}");

    let cfg_fifo = root.join("cfg.fifo");
    assert!(Command::new("mkfifo")
        .arg(&cfg_fifo)
        .status()
        .unwrap()
        .success());
    let repo2 = root.join("repo2");
    init_repo(&repo2);
    let t1 = Instant::now();
    let payload = format!(
        r#"{{"session_id":"s1","cwd":{},"tool_name":"Write","tool_input":{{"file_path":"src/lib.rs","content":"x"}}}}"#,
        mh_json::Value::str(repo2.to_string_lossy()).to_json()
    );
    let (_rc, _out) = run_pre_tool(
        &repo2,
        "claude",
        &payload,
        &[("MEM_HARNESS_CONFIG", cfg_fifo.to_str().unwrap())],
    );
    assert!(
        t1.elapsed().as_secs() < 3,
        "FIFO MEM_HARNESS_CONFIG must not hang"
    );
    let _ = fs::remove_dir_all(&root);
}
