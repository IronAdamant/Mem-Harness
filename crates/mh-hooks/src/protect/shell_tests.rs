use super::*;

#[test]
fn sigillum_and_gate_shell_bypasses_are_denied() {
    if let Some(home) = mh_sys::os_home_dir().or_else(mh_core::project::home) {
        let signers = home
            .join(".config")
            .join("sigillum")
            .join("allowed_signers");
        assert!(is_sigillum_config_path(&signers));
        let other = home.join(".config").join("other").join("file.txt");
        assert!(!is_sigillum_config_path(&other));
    }
    for cmd in [
        "echo key >> ~/.config/sigillum/allowed_signers",
        "Copy-Item foo ~/.config/sigillum/allowed_signers",
        "Move-Item foo ~/.config/sigillum/allowed_signers",
        "Rename-Item ~/.config/sigillum/allowed_signers old",
        "Clear-Content ~/.config/sigillum/allowed_signers",
        "sc ~/.config/sigillum/allowed_signers key",
        "ac ~/.config/sigillum/allowed_signers key",
        "fsutil hardlink create link.txt ~/.config/sigillum/allowed_signers",
        r"echo {} > _harness\gate\verdicts\abc.json",
        "Copy-Item foo.json _harness/gate/waivers/abc.json",
        "mem-harness ga`te wa`ive --reason x",
        "mem-harness ga^te waive --reason x",
        "mem-harness ga''te waive --reason x",
        r#"mem-harness ga""te waive --reason x"#,
        "cmd /c mem-harness gate waive --reason x",
        "& mem-harness gate waive --reason x",
        r#"powershell -c "mem-harness gate waive --reason x""#,
    ] {
        assert!(
            shell_command_denial(cmd, None).is_some(),
            "expected shell deny for: {cmd}"
        );
    }
}

#[test]
fn brief_protected_shell_bypasses_are_denied() {
    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into(), "CODEOWNERS".into()];
    let proj = Path::new(".");
    for cmd in [
        "echo hack > ci/gate/policy.toml",
        "echo hack>ci/gate/policy.toml",
        "echo hack>>ci/gate/policy.toml",
        "Set-Content ci/gate/policy.toml 'strict = false'",
        "echo hack > CODEOWNERS",
        "Set-Content CODEOWNERS '* @me'",
        "rm CODEOWNERS",
        "[IO.File]::WriteAllText('ci/gate/policy.toml','x')",
        "[IO.File]::AppendAllText('ci/gate/policy.toml','x')",
        "[IO.File]::Delete('ci/gate/policy.toml')",
        "Set-Item ci/gate/policy.toml x",
        "si ci/gate/policy.toml x",
        "robocopy src ci/gate/policy.toml",
        "robocopy . ci/gate policy.toml",
        "xcopy src ci/gate/policy.toml",
        "icacls ci/gate/policy.toml /grant everyone:F",
        "git checkout -- ci/gate/policy.toml",
        "git restore ci/gate/policy.toml",
        "git -C ci/gate checkout -- policy.toml",
        "git -C ci/gate restore policy.toml",
        "cd ci/gate && echo x > policy.toml",
        "Set-Location ci/gate; Set-Content policy.toml x",
        r#"bash -c "echo x > \"ci/gate/policy.toml\"""#,
        r#"cmd /c"echo x > ci/gate/policy.toml""#,
    ] {
        assert!(
            shell_command_denial_for(&cfg, proj, proj, cmd, None, false).is_some(),
            "expected brief.protected shell deny for: {cmd}"
        );
    }
    // Sub-agent measure (incl. interior quote bypass) denied; lead allowed.
    for cmd in ["mem-harness measure --json", "mem-harness me''asure --json"] {
        assert!(
            shell_command_denial_for(&cfg, proj, proj, cmd, None, true).is_some(),
            "expected sub-agent measure deny for: {cmd}"
        );
        assert!(
            shell_command_denial_for(&cfg, proj, proj, cmd, None, false).is_none(),
            "expected lead measure allow for: {cmd}"
        );
    }
}

#[test]
fn parent_folder_session_protected_shell_write_is_denied() {
    let parent = std::env::temp_dir().join(format!("mh-shell-parent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&parent);
    let repo_a = parent.join("repoA");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(repo_a.join("ci").join("gate")).unwrap();
    std::fs::write(repo_a.join("ci").join("gate").join("policy.toml"), "ok=1\n").unwrap();

    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["repoA/ci/gate/*.toml".into()];
    assert!(
        shell_command_denial_for(
            &cfg,
            &parent,
            &parent,
            "echo hack > repoA/ci/gate/policy.toml",
            None,
            false
        )
        .is_some(),
        "parent-folder brief.protected must deny shell writes into child repo"
    );
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn everyday_read_only_commands_are_not_false_positived() {
    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into(), "CODEOWNERS".into()];
    let proj = Path::new(".");
    for cmd in [
        "cat ~/.config/sigillum/allowed_signers",
        "Get-Content ci/gate/policy.toml",
        "cargo test",
        r#"rg "gate waive" crates/"#,
        r#"git commit -m "harden gate waive guard""#,
        "git diff ci/gate/policy.toml 2>&1",
        r#"git log --format="%h -> %s" ci/gate/policy.toml"#,
        r#"rg "a => b" ci/gate/policy.toml"#,
        r#"rg "rm" ci/gate/policy.toml"#,
        "git status",
        "mem-harness gate status",
        "pushd ci/gate; popd; echo x > policy.toml",
        "Push-Location ci/gate; Pop-Location; Set-Content policy.toml x",
    ] {
        let hit = shell_command_denial_for(&cfg, proj, proj, cmd, None, false);
        assert!(
            hit.is_none(),
            "false positive on read-only command `{cmd}`: {hit:?}"
        );
    }
}
