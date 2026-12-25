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
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    let wt = d.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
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
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    let wt = d.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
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
