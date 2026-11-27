//! Tests against real temporary repositories, with git's global and system
//! configuration switched off so the machine's settings can't leak in.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use super::*;

fn hermetic_env() -> Vec<(OsString, OsString)> {
    vec![
        ("GIT_CONFIG_GLOBAL".into(), null_device().into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_AUTHOR_NAME".into(), "Helm Test".into()),
        ("GIT_AUTHOR_EMAIL".into(), "test@example.invalid".into()),
        ("GIT_COMMITTER_NAME".into(), "Helm Test".into()),
        ("GIT_COMMITTER_EMAIL".into(), "test@example.invalid".into()),
    ]
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(hermetic_env())
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

/// A repository with one commit containing `a.txt`.
fn repo() -> (tempfile::TempDir, Repo) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "first"]);
    let repo = Repo::discover_with_env(dir.path(), hermetic_env()).expect("a repository");
    (dir, repo)
}

#[test]
fn names_the_current_branch() {
    let (dir, repo) = repo();
    assert_eq!(repo.current_branch().as_deref(), Some("main"));
    git(dir.path(), &["checkout", "-q", "-b", "feature/x"]);
    assert_eq!(repo.current_branch().as_deref(), Some("feature/x"));
    git(dir.path(), &["checkout", "-q", "--detach"]);
    assert_eq!(repo.current_branch(), None);
}

#[test]
fn discovers_the_root_from_a_subfolder() {
    let (dir, _) = repo();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let repo = Repo::discover_with_env(&dir.path().join("sub"), hermetic_env()).unwrap();
    assert_eq!(
        repo.root().canonicalize().unwrap(),
        dir.path().canonicalize().unwrap()
    );
    let plain = tempfile::tempdir().unwrap();
    assert!(Repo::discover_with_env(plain.path(), hermetic_env()).is_none());
}

#[test]
fn status_reports_each_kind_of_change() {
    let (dir, repo) = repo();
    std::fs::write(dir.path().join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::write(dir.path().join("new.txt"), "fresh\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "s\n").unwrap();
    git(dir.path(), &["add", "staged.txt"]);

    let status = repo.status().unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    let a = status.files.iter().find(|f| f.path == "a.txt").unwrap();
    assert_eq!(a.worktree, Some(Change::Modified));
    assert_eq!(a.unstaged_lines, Some((2, 1)));
    let staged = status
        .files
        .iter()
        .find(|f| f.path == "staged.txt")
        .unwrap();
    assert_eq!(staged.index, Some(Change::Added));
    assert_eq!(staged.staged_lines, Some((1, 0)));
    assert!(status.untracked().any(|f| f.path == "new.txt"));
}

#[test]
fn renames_are_detected() {
    let (dir, repo) = repo();
    git(dir.path(), &["mv", "a.txt", "b.txt"]);
    let status = repo.status().unwrap();
    let renamed = status.staged().next().unwrap();
    assert_eq!(renamed.index, Some(Change::Renamed));
    assert_eq!(renamed.path, "b.txt");
    assert_eq!(renamed.orig_path.as_deref(), Some("a.txt"));
}

#[test]
fn stage_unstage_and_commit() {
    let (dir, repo) = repo();
    std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
    repo.stage(&["a.txt".into()]).unwrap();
    assert_eq!(repo.status().unwrap().staged().count(), 1);
    repo.unstage(&["a.txt".into()]).unwrap();
    assert_eq!(repo.status().unwrap().staged().count(), 0);

    assert!(matches!(repo.commit("  "), Err(Error::Invalid(_))));
    repo.stage_all().unwrap();
    let hash = repo.commit("Change a").unwrap();
    assert!(!hash.is_empty());
    assert!(repo.status().unwrap().is_clean());
}

#[test]
fn unstage_works_before_the_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("x.txt"), "x").unwrap();
    git(dir.path(), &["add", "x.txt"]);
    let repo = Repo::discover_with_env(dir.path(), hermetic_env()).unwrap();
    repo.unstage(&["x.txt".into()]).unwrap();
    let status = repo.status().unwrap();
    assert!(status.untracked().any(|f| f.path == "x.txt"));
}

#[test]
fn diffs_each_side() {
    let (dir, repo) = repo();
    std::fs::write(dir.path().join("a.txt"), "one\nthree\n").unwrap();
    let unstaged = repo.file_diff("a.txt", DiffSide::Unstaged).unwrap();
    assert!(unstaged.contains("-two") && unstaged.contains("+three"));
    repo.stage(&["a.txt".into()]).unwrap();
    let staged = repo.file_diff("a.txt", DiffSide::Staged).unwrap();
    assert!(staged.contains("+three"));
    std::fs::write(dir.path().join("new.txt"), "hello\n").unwrap();
    let untracked = repo.file_diff("new.txt", DiffSide::Untracked).unwrap();
    assert!(untracked.contains("+hello"));
    assert!(repo.file_diff("../outside", DiffSide::Unstaged).is_err());
}

#[test]
fn pushes_to_a_remote_and_sets_upstream() {
    let (dir, repo) = repo();
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        dir.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let message = repo.push().unwrap();
    assert!(message.contains("origin"), "{message}");
    let status = repo.status().unwrap();
    assert_eq!(status.upstream.as_deref(), Some("origin/main"));

    std::fs::write(dir.path().join("a.txt"), "next\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit("Next").unwrap();
    assert_eq!(repo.status().unwrap().ahead, 1);
    repo.push().unwrap();
    assert_eq!(repo.status().unwrap().ahead, 0);
}

#[test]
fn push_without_a_remote_explains_why() {
    let (_dir, repo) = repo();
    let error = repo.push().unwrap_err();
    assert!(error.to_string().contains("no remote"), "{error}");
}

#[test]
fn lists_and_searches_files() {
    let (dir, repo) = repo();
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "Needle").unwrap();
    std::fs::write(dir.path().join("new.txt"), "a needle here\n").unwrap();
    let files = repo.list_files().unwrap();
    assert!(files.contains(&"a.txt".to_string()));
    assert!(files.contains(&"new.txt".to_string()));
    assert!(!files.contains(&"ignored.txt".to_string()));

    let hits = repo.grep("NEEDLE", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "new.txt");
    assert_eq!(hits[0].line, 1);
    assert!(repo.grep("absent-term", 10).unwrap().is_empty());
}

#[test]
fn worktrees_get_their_own_branch() {
    let (dir, repo) = repo();
    assert!(repo.has_commits());
    let place = tempfile::tempdir().unwrap();
    let path = place.path().join("swarm/ada");
    repo.add_worktree(&path, "helm/parser/ada", None).unwrap();
    assert!(path.join("a.txt").exists());
    let worktree = Repo::discover_with_env(&path, hermetic_env()).unwrap();
    assert_eq!(
        worktree.status().unwrap().branch.as_deref(),
        Some("helm/parser/ada")
    );
    assert_eq!(
        worktree.main_worktree().unwrap().canonicalize().unwrap(),
        dir.path().canonicalize().unwrap()
    );
    // The main checkout is untouched.
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("main"));

    assert!(matches!(
        repo.add_worktree(&path, "helm/parser/other", None),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        repo.add_worktree(&place.path().join("bad"), "bad name..", None),
        Err(Error::Invalid(_))
    ));

    std::fs::write(path.join("new.txt"), "work").unwrap();
    assert!(
        repo.remove_worktree(&path, false).is_err(),
        "unsaved work is kept"
    );
    repo.remove_worktree(&path, true).unwrap();
    assert!(!path.exists());

    let empty = tempfile::tempdir().unwrap();
    git(empty.path(), &["init", "-q", "-b", "main"]);
    let empty = Repo::discover_with_env(empty.path(), hermetic_env()).unwrap();
    assert!(!empty.has_commits());
    drop(dir);
}

#[test]
fn merges_branches_and_undoes_conflicts() {
    let (dir, repo) = repo();
    let place = tempfile::tempdir().unwrap();
    let worker = place.path().join("bo");
    repo.add_worktree(&worker, "work/bo", None).unwrap();
    let bo = Repo::discover_with_env(&worker, hermetic_env()).unwrap();

    assert_eq!(
        repo.merge("work/bo", "nothing", false).unwrap(),
        MergeOutcome::UpToDate
    );

    // Work left uncommitted is committed on request.
    std::fs::write(worker.join("b.txt"), "bee\n").unwrap();
    assert!(bo.commit_all("bo's work").unwrap().is_some());
    assert_eq!(bo.commit_all("again").unwrap(), None);
    let stat = repo.diff_stat("main", "work/bo").unwrap();
    assert_eq!((stat.files, stat.added, stat.removed), (1, 1, 0));
    assert!(
        repo.diff_branch("main", "work/bo")
            .unwrap()
            .contains("+bee")
    );

    let MergeOutcome::Merged(hash) = repo.merge("work/bo", "Merge bo", false).unwrap() else {
        panic!("merged");
    };
    assert!(!hash.is_empty());
    assert!(dir.path().join("b.txt").exists());

    // Both sides change the same line: the merge is undone.
    std::fs::write(worker.join("a.txt"), "one\nBO\n").unwrap();
    bo.commit_all("bo edits a").unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\nMAIN\n").unwrap();
    repo.commit_all("main edits a").unwrap();
    assert_eq!(
        repo.merge("work/bo", "Merge bo again", false).unwrap(),
        MergeOutcome::Conflicts(vec!["a.txt".into()])
    );
    assert!(repo.status().unwrap().is_clean(), "the merge was undone");
    assert_eq!(
        repo.merge("work/bo", "Squash bo", true).unwrap(),
        MergeOutcome::Conflicts(vec!["a.txt".into()])
    );
    assert!(repo.status().unwrap().is_clean(), "the squash was undone");

    // Uncommitted changes block a merge.
    std::fs::write(dir.path().join("a.txt"), "dirty\n").unwrap();
    assert!(matches!(
        repo.merge("work/bo", "m", false),
        Err(Error::Invalid(_))
    ));
    assert!(repo.diff_uncommitted().unwrap().contains("+dirty"));
}

#[test]
fn squash_merges_make_one_commit() {
    let (dir, repo) = repo();
    let place = tempfile::tempdir().unwrap();
    let worker = place.path().join("cy");
    repo.add_worktree(&worker, "work/cy", None).unwrap();
    let cy = Repo::discover_with_env(&worker, hermetic_env()).unwrap();
    for name in ["c1.txt", "c2.txt"] {
        std::fs::write(worker.join(name), name).unwrap();
        cy.commit_all(name).unwrap();
    }
    let MergeOutcome::Merged(_) = repo.merge("work/cy", "Squash cy", true).unwrap() else {
        panic!("merged");
    };
    assert!(dir.path().join("c2.txt").exists());
    let log = Command::new("git")
        .args(["-C", dir.path().to_str().unwrap(), "log", "--oneline"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout).lines().count(), 2);
}
