use super::*;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mh-storage-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

#[test]
fn ids_are_stable_readable_and_distinct() {
    let a = project_id(Path::new("/work/my repo"));
    assert!(
        a.starts_with("my_repo-") && a.len() == "my_repo-".len() + 16,
        "{a}"
    );
    assert_eq!(a, project_id(Path::new("/work/my repo")));
    assert_ne!(a, project_id(Path::new("/other/my repo")));
    assert!(project_id(Path::new("/x/.hidden")).starts_with("hidden-"));
    assert!(project_id(Path::new("/")).starts_with("project-"));
    let long = project_id(Path::new(&format!("/x/{}", "a".repeat(100))));
    assert_eq!(long.len(), 40 + 1 + 16);
}

#[test]
fn exclude_block_is_added_once_and_replaced() {
    let d = tmp("exclude");
    std::fs::create_dir_all(d.join(".git").join("info")).unwrap();
    std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let file = d.join(".git/info/exclude");
    std::fs::write(&file, "# user line\n*.log\n").unwrap();
    let names = vec![".chisel".to_string(), ".trammel/".to_string()];
    assert!(ensure_git_exclude(&d, &names).unwrap());
    assert!(
        !ensure_git_exclude(&d, &names).unwrap(),
        "rewritten unchanged"
    );
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# user line\n*.log\n\n"), "{text}");
    assert!(text.contains("\n.chisel/\n.trammel/\n"), "{text}");
    assert!(ensure_git_exclude(&d, &[".stele-context".to_string()]).unwrap());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        !text.contains(".chisel/") && text.contains(".stele-context/"),
        "{text}"
    );
    assert_eq!(text.matches(EXCLUDE_BEGIN).count(), 1);
    std::fs::create_dir_all(d.join("sub")).unwrap();
    assert!(!ensure_git_exclude(&d.join("sub"), &[".stele-context".to_string()]).unwrap());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_worktree_uses_the_common_git_folder() {
    let d = tmp("worktree");
    let common = d.join("main/.git");
    let wt_git = common.join("worktrees/wt");
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    let wt = d.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
    std::fs::write(
        wt_git.join("gitdir"),
        format!("{}\n", wt.join(".git").display()),
    )
    .unwrap();
    let got = git_common_dir(&wt).unwrap().canonicalize().unwrap();
    assert_eq!(got, common.canonicalize().unwrap());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_worktree_says_once_that_it_wrote_the_shared_exclude() {
    let d = tmp("wt-note");
    let common = d.join("main/.git");
    let wt_git = common.join("worktrees/wt");
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    let wt = d.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
    std::fs::write(
        wt_git.join("gitdir"),
        format!("{}\n", wt.join(".git").display()),
    )
    .unwrap();
    let names = vec![".chisel".to_string()];
    let line = ensure_git_exclude_noted(&wt, &names).unwrap().unwrap();
    let file = crate::project::canonical(&common)
        .unwrap()
        .join("info")
        .join("exclude");
    assert_eq!(
        line,
        format!(
            "- Added tool-store ignores to {}, shared by every worktree of this repo.",
            file.display()
        )
    );
    assert!(std::fs::read_to_string(&file).unwrap().contains(".chisel/"));
    assert_eq!(ensure_git_exclude_noted(&wt, &names).unwrap(), None);
    let more = vec![".chisel".to_string(), ".trammel".to_string()];
    assert_eq!(ensure_git_exclude_noted(&wt, &more).unwrap(), None);
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .contains(".trammel/"));
    let main = d.join("main");
    std::fs::write(&file, "").unwrap();
    assert_eq!(ensure_git_exclude_noted(&main, &names).unwrap(), None);
    assert!(std::fs::read_to_string(&file).unwrap().contains(".chisel/"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn no_git_no_exclude() {
    let d = tmp("nogit");
    if git_common_dir(&d).is_none() {
        assert!(!ensure_git_exclude(&d, &[".x".to_string()]).unwrap());
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn swarmnotes_shared_is_not_excluded_from_git_status() {
    use std::process::Command;
    let d = tmp("swarmnotes-shared");
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&d)
        .output()
        .expect("git init");
    assert!(init.status.success());

    let cfg = crate::Config::builtin();
    assert!(ensure_git_exclude(&d, &cfg.git_exclude).unwrap());
    let exclude = std::fs::read_to_string(d.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.contains(".swarmnotes/*\n!.swarmnotes/_shared/\n"),
        "{exclude}"
    );
    assert!(
        !exclude.lines().any(|l| l == ".swarmnotes/"),
        "whole-directory .swarmnotes/ must not hide _shared/: {exclude}"
    );

    std::fs::create_dir_all(d.join(".swarmnotes/_shared/domain")).unwrap();
    std::fs::create_dir_all(d.join(".swarmnotes/local")).unwrap();
    std::fs::write(d.join(".swarmnotes/ephemeral.md"), "scratch\n").unwrap();
    std::fs::write(d.join(".swarmnotes/local/wip.md"), "wip\n").unwrap();
    std::fs::write(d.join(".swarmnotes/_shared/rule.md"), "durable\n").unwrap();
    std::fs::write(d.join(".swarmnotes/_shared/domain/pack.md"), "pack\n").unwrap();

    let status = Command::new("git")
        .args(["--no-optional-locks", "status", "--porcelain=v1", "-uall"])
        .current_dir(&d)
        .output()
        .expect("git status");
    assert!(status.status.success());
    let out = String::from_utf8_lossy(&status.stdout);
    assert!(out.contains(".swarmnotes/_shared/rule.md"), "{out}");
    assert!(out.contains(".swarmnotes/_shared/domain/pack.md"), "{out}");
    assert!(!out.contains("ephemeral.md"), "{out}");
    assert!(!out.contains("local/wip.md"), "{out}");

    let ig_scratch = Command::new("git")
        .args([
            "--no-optional-locks",
            "check-ignore",
            ".swarmnotes/ephemeral.md",
        ])
        .current_dir(&d)
        .output()
        .expect("git check-ignore");
    assert!(ig_scratch.status.success(), "ephemeral must be ignored");
    let ig_shared = Command::new("git")
        .args([
            "--no-optional-locks",
            "check-ignore",
            ".swarmnotes/_shared/rule.md",
        ])
        .current_dir(&d)
        .output()
        .expect("git check-ignore");
    assert!(
        !ig_shared.status.success(),
        "durable .swarmnotes/_shared/rule.md must NOT be ignored"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn gitdir_and_commondir_reject_non_git_dirs_and_refused_roots() {
    let d = tmp("gitdir-hardening");

    // 1. `.git` file pointing to an arbitrary non-git directory (no `HEAD`) is rejected.
    let fake_target = d.join("not-a-git-dir");
    std::fs::create_dir_all(&fake_target).unwrap();
    let repo_a = d.join("repo-a");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::write(
        repo_a.join(".git"),
        format!("gitdir: {}\n", fake_target.display()),
    )
    .unwrap();
    assert!(git_common_dir(&repo_a).is_none());
    assert!(!ensure_git_exclude(&repo_a, &[".chisel".to_string()]).unwrap());
    assert!(!fake_target.join("info").exists());

    // 2. `.git` file pointing to a refused root (`$HOME` / OS system dir) is rejected.
    let repo_b = d.join("repo-b");
    std::fs::create_dir_all(&repo_b).unwrap();
    let sys_target = if cfg!(windows) { r"C:\Windows" } else { "/etc" };
    std::fs::write(repo_b.join(".git"), format!("gitdir: {sys_target}\n")).unwrap();
    assert!(git_common_dir(&repo_b).is_none());

    // 3. Worktree `commondir` traversing to a non-git directory (no `HEAD`) is rejected.
    let repo_c = d.join("repo-c");
    let wt_git = d.join("wt-git");
    std::fs::create_dir_all(&repo_c).unwrap();
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../not-a-git-dir\n").unwrap();
    std::fs::write(
        repo_c.join(".git"),
        format!("gitdir: {}\n", wt_git.display()),
    )
    .unwrap();
    assert!(git_common_dir(&repo_c).is_none());
    assert!(!ensure_git_exclude(&repo_c, &[".chisel".to_string()]).unwrap());
    assert!(!fake_target.join("info").exists());

    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn write_git_exclude_refuses_symlinks_on_git_info_and_exclude() {
    use std::os::unix::fs::symlink;

    let d = tmp("exclude-symlinks");
    let victim_dir = d.join("victim-dir");
    std::fs::create_dir_all(&victim_dir).unwrap();
    let victim_file = d.join("victim.txt");
    std::fs::write(&victim_file, "untouched\n").unwrap();

    // 1. `<git>` itself is a symlink.
    let r_git = d.join("repo-sym-git");
    std::fs::create_dir_all(&r_git).unwrap();
    symlink(&victim_dir, r_git.join(".git")).unwrap();
    let err = ensure_git_exclude(&r_git, &[".chisel".to_string()]).unwrap_err();
    assert!(
        err.contains("refusing to write git exclude through symlink"),
        "{err}"
    );
    assert!(!victim_dir.join("info").exists());

    // 2. `<git>/info` is a symlink.
    let r_info = d.join("repo-sym-info");
    std::fs::create_dir_all(r_info.join(".git")).unwrap();
    std::fs::write(r_info.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    symlink(&victim_dir, r_info.join(".git/info")).unwrap();
    let err = ensure_git_exclude(&r_info, &[".chisel".to_string()]).unwrap_err();
    assert!(
        err.contains("refusing to write git exclude through symlink"),
        "{err}"
    );
    assert!(!victim_dir.join("exclude").exists());

    // 3. `<git>/info/exclude` is a symlink.
    let r_exc = d.join("repo-sym-exclude");
    std::fs::create_dir_all(r_exc.join(".git/info")).unwrap();
    std::fs::write(r_exc.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    symlink(&victim_file, r_exc.join(".git/info/exclude")).unwrap();
    let err = ensure_git_exclude(&r_exc, &[".chisel".to_string()]).unwrap_err();
    assert!(
        err.contains("refusing to write git exclude through symlink"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim_file).unwrap(),
        "untouched\n"
    );

    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn meta1_p1_m4_lexically_clean_saturates_root_and_blocks_cross_repo_gitdir() {
    // 1. `lexically_clean` saturates `..` at filesystem root (never producing `/../etc`).
    if !cfg!(windows) {
        assert_eq!(
            lexically_clean(Path::new("/a/../../etc")),
            Path::new("/etc")
        );
        assert_eq!(
            lexically_clean(Path::new("/../../../etc/passwd")),
            Path::new("/etc/passwd")
        );
    }

    let d = tmp("meta1-m4");

    // 2. `.git` directory without `HEAD` is rejected.
    let no_head = d.join("no-head");
    std::fs::create_dir_all(no_head.join(".git")).unwrap();
    assert!(git_common_dir(&no_head).is_none());
    assert!(!ensure_git_exclude(&no_head, &[".chisel".to_string()]).unwrap());

    // 3. Cross-repo arbitrary `gitdir:` pointing to another valid repo's `.git`
    //    (without a `<git>/gitdir` back-pointer matching attacker's `.git`) is rejected!
    let victim = d.join("victim");
    std::fs::create_dir_all(victim.join(".git/info")).unwrap();
    std::fs::write(victim.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(victim.join(".git/info/exclude"), "# victim\n").unwrap();

    let attacker = d.join("attacker");
    std::fs::create_dir_all(&attacker).unwrap();
    std::fs::write(
        attacker.join(".git"),
        format!("gitdir: {}\n", victim.join(".git").display()),
    )
    .unwrap();
    assert!(git_common_dir(&attacker).is_none());
    assert!(!ensure_git_exclude(&attacker, &[".chisel".to_string()]).unwrap());
    assert_eq!(
        std::fs::read_to_string(victim.join(".git/info/exclude")).unwrap(),
        "# victim\n"
    );

    // 4. Forged `commondir` inside repo-local gitdir attempting to escape to victim repo is rejected.
    let forged = d.join("forged");
    let inner_git = forged.join("inner_git");
    std::fs::create_dir_all(&inner_git).unwrap();
    std::fs::write(inner_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        inner_git.join("commondir"),
        format!("{}\n", victim.join(".git").display()),
    )
    .unwrap();
    std::fs::write(forged.join(".git"), "gitdir: inner_git\n").unwrap();
    assert!(git_common_dir(&forged).is_none());
    assert!(!ensure_git_exclude(&forged, &[".chisel".to_string()]).unwrap());
    assert_eq!(
        std::fs::read_to_string(victim.join(".git/info/exclude")).unwrap(),
        "# victim\n"
    );

    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn meta1_p1_m4_rejects_intermediate_symlink_components_and_symlink_head() {
    use std::os::unix::fs::symlink;

    let d = tmp("meta1-m4-sym");
    let victim = d.join("victim");
    std::fs::create_dir_all(victim.join("real_git/info")).unwrap();
    std::fs::write(victim.join("real_git/HEAD"), "ref: refs/heads/main\n").unwrap();

    // 1. Intermediate symlink component from `dir` to `gitdir:` target is rejected.
    let repo = d.join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    symlink(&victim, repo.join("sub/link")).unwrap();
    std::fs::write(repo.join(".git"), "gitdir: sub/link/real_git\n").unwrap();
    assert!(git_common_dir(&repo).is_none());
    let err = ensure_git_exclude(&repo, &[".chisel".to_string()]).unwrap_err();
    assert!(
        err.contains("refusing to write git exclude through symlink"),
        "{err}"
    );
    assert!(!victim.join("real_git/info/exclude").exists());

    // 2. `.git` directory with symlink `HEAD` is rejected.
    let sym_head = d.join("sym-head");
    std::fs::create_dir_all(sym_head.join(".git")).unwrap();
    let real_head = d.join("real_head");
    std::fs::write(&real_head, "ref: refs/heads/main\n").unwrap();
    symlink(&real_head, sym_head.join(".git/HEAD")).unwrap();
    assert!(git_common_dir(&sym_head).is_none());

    let _ = std::fs::remove_dir_all(&d);
}
