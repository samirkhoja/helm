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
fn a_reviewed_commit_is_exactly_what_was_reviewed() {
    let (dir, repo) = repo();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    repo.stage(&["a.txt".into()]).unwrap();
    let reviewed = repo.index_tree().unwrap();
    // Something else gets staged before the commit.
    std::fs::write(dir.path().join("b.txt"), "new\n").unwrap();
    repo.stage_all().unwrap();
    let head = repo.head();
    assert!(matches!(
        repo.commit_tree("Change a", &reviewed),
        Err(Error::Invalid(_))
    ));
    assert_eq!(repo.head(), head, "nothing was committed");

    repo.unstage(&["b.txt".into()]).unwrap();
    assert_eq!(repo.index_tree().unwrap(), reviewed);
    repo.commit_tree("Change a", &reviewed).unwrap();
    assert_ne!(repo.head(), head);
}

#[test]
fn a_reviewed_push_is_of_the_commit_that_was_reviewed() {
    let (dir, repo) = repo();
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    let url = remote.path().to_string_lossy().into_owned();
    git(dir.path(), &["remote", "add", "origin", &url]);
    let head = repo.head().unwrap();
    for (branch, commit) in [("other", head.as_str()), ("main", "0123")] {
        assert!(matches!(
            repo.push_at(branch, commit),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(
        repo.push_at("main", &head).unwrap(),
        "Pushed main to origin."
    );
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

#[test]
fn names_exactly_what_a_merge_would_bring_in() {
    let (dir, repo) = repo();
    let place = tempfile::tempdir().unwrap();
    let path = place.path().join("bo");
    repo.add_worktree(&path, "helm/bo", None).unwrap();
    let bo = Repo::discover_with_env(&path, hermetic_env()).unwrap();
    let letters = |incoming: &Incoming| -> Vec<(String, char)> {
        let files = repo.incoming_files(incoming).unwrap();
        files
            .iter()
            .map(|file| (file.path.clone(), file.index.unwrap().letter()))
            .collect()
    };

    let nothing = repo.incoming("helm/bo", Some(&bo)).unwrap();
    assert_eq!(nothing.base, repo.head().unwrap());
    assert!(letters(&nothing).is_empty());

    // Committed, staged, changed and new work all count, and looking at it
    // changes nothing.
    std::fs::write(path.join("made.txt"), "made\n").unwrap();
    bo.commit_all("made").unwrap();
    std::fs::write(path.join("a.txt"), "one\nTWO\n").unwrap();
    std::fs::write(path.join("staged.txt"), "s\n").unwrap();
    bo.stage(&["staged.txt".into()]).unwrap();
    std::fs::write(path.join("new *.txt"), "n\n").unwrap();
    let before = bo.status().unwrap();
    let seen = repo.incoming("helm/bo", Some(&bo)).unwrap();
    assert_eq!(bo.status().unwrap(), before);
    assert_eq!(
        letters(&seen),
        [
            ("a.txt".into(), 'M'),
            ("made.txt".into(), 'A'),
            ("new *.txt".into(), 'A'),
            ("staged.txt".into(), 'A'),
        ]
    );
    let files = repo.incoming_files(&seen).unwrap();
    assert_eq!(files[0].staged_lines, Some((1, 1)));
    let diff = repo.incoming_diff(&seen, &files[0]).unwrap();
    assert!(diff.contains("-two\n+TWO"), "{diff}");
    assert!(repo.incoming_diff(&seen, &files[2]).unwrap().contains("+n"));

    // Committing the same work doesn't make it something else.
    bo.commit_all("the rest").unwrap();
    assert_eq!(repo.incoming("helm/bo", Some(&bo)).unwrap(), seen);
    assert_eq!(repo.incoming("helm/bo", None).unwrap(), seen);
    let commit = repo.branch_commit("helm/bo").unwrap();
    assert_eq!(repo.incoming_commit(&commit).unwrap(), seen);

    // Nor do commits on this side, but one more change does.
    std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
    repo.commit_all("other").unwrap();
    assert_eq!(repo.incoming("helm/bo", Some(&bo)).unwrap(), seen);
    std::fs::write(path.join("made.txt"), "changed\n").unwrap();
    assert_ne!(repo.incoming("helm/bo", Some(&bo)).unwrap(), seen);
}

#[test]
fn a_reviewed_folder_is_committed_whole_or_not_at_all() {
    let (dir, repo) = repo();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("a.txt", "one\nTWO\n");
    write("staged.txt", "s\n");
    repo.stage(&["staged.txt".into()]).unwrap();
    write("new.txt", "n\n");
    let before = repo.status().unwrap();
    let seen = repo.uncommitted().unwrap();
    let files = repo.incoming_files(&seen).unwrap();
    let names: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(names, ["a.txt", "new.txt", "staged.txt"]);
    // Looking changes nothing, and neither does a commit that's refused.
    assert_eq!(repo.status().unwrap(), before);
    write("new.txt", "something else\n");
    let changed = repo.status().unwrap();
    assert!(repo.commit_uncommitted("all of it", &seen).is_err());
    assert!(
        repo.commit_uncommitted(" ", &repo.uncommitted().unwrap())
            .is_err()
    );
    assert_eq!(repo.status().unwrap(), changed);

    write("new.txt", "n\n");
    let head = repo.head();
    repo.commit_uncommitted("all of it", &seen).unwrap();
    assert_ne!(repo.head(), head);
    assert!(repo.status().unwrap().is_clean());
    // The same files on top of another commit aren't what was reviewed.
    assert_ne!(repo.uncommitted().unwrap(), seen);
}

#[test]
fn a_first_commit_can_be_reviewed_too() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let repo = Repo::discover_with_env(dir.path(), hermetic_env()).unwrap();
    std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    let seen = repo.uncommitted().unwrap();
    let files = repo.incoming_files(&seen).unwrap();
    assert_eq!(files[0].staged_lines, Some((1, 0)));
    assert!(repo.incoming_diff(&seen, &files[0]).unwrap().contains("+a"));
    assert!(repo.commit_uncommitted("first", &seen).is_ok());
    assert!(repo.status().unwrap().is_clean());
}

#[test]
fn conflicts_are_not_for_committing() {
    let (dir, repo) = repo();
    let place = tempfile::tempdir().unwrap();
    let path = place.path().join("bo");
    repo.add_worktree(&path, "helm/bo", None).unwrap();
    let bo = Repo::discover_with_env(&path, hermetic_env()).unwrap();
    std::fs::write(path.join("a.txt"), "theirs\n").unwrap();
    bo.commit_all("theirs").unwrap();
    std::fs::write(dir.path().join("a.txt"), "ours\n").unwrap();
    repo.commit_all("ours").unwrap();
    let _ = repo.run(&["merge", "helm/bo"]);
    let error = repo.uncommitted().unwrap_err().to_string();
    assert!(error.contains("conflicts"), "{error}");
}

#[test]
fn incoming_moves_name_both_paths() {
    let (_dir, repo) = repo();
    let place = tempfile::tempdir().unwrap();
    let path = place.path().join("bo");
    repo.add_worktree(&path, "bo", None).unwrap();
    let bo = Repo::discover_with_env(&path, hermetic_env()).unwrap();
    std::fs::rename(path.join("a.txt"), path.join("b.txt")).unwrap();
    let seen = repo.incoming("bo", Some(&bo)).unwrap();
    let files = repo.incoming_files(&seen).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "b.txt");
    assert_eq!(files[0].orig_path.as_deref(), Some("a.txt"));
    let diff = repo.incoming_diff(&seen, &files[0]).unwrap();
    assert!(diff.contains("rename from a.txt"), "{diff}");
}

#[test]
fn commits_one_folder_and_leaves_the_rest() {
    let (dir, repo) = repo();
    let notes = dir.path().join("notes/map");
    std::fs::create_dir_all(&notes).unwrap();
    assert!(!repo.commit_only("notes/map", "Nothing").unwrap());
    std::fs::write(notes.join("a.json"), "a\n").unwrap();
    std::fs::write(notes.join("b.json"), "b\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "s\n").unwrap();
    std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
    repo.stage(&["staged.txt".into()]).unwrap();
    assert!(repo.commit_only("notes/map", "Notes").unwrap());

    std::fs::remove_file(notes.join("a.json")).unwrap();
    assert!(repo.commit_only("notes/map", "Fewer notes").unwrap());
    assert!(!repo.commit_only("notes/map", "Again").unwrap());
    let status = repo.status().unwrap();
    let staged: Vec<&str> = status.staged().map(|file| file.path.as_str()).collect();
    let unstaged: Vec<&str> = status.unstaged().map(|file| file.path.as_str()).collect();
    assert_eq!((staged, unstaged), (vec!["staged.txt"], vec!["a.txt"]));
}

#[test]
fn conflicts_in_one_folder_can_be_settled_by_the_branch() {
    for squash in [false, true] {
        let (dir, repo) = repo();
        let write = |root: &Path, name: &str, text: &str| {
            let path = root.join("map").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for name in ["both.json", "gone-here.json", "gone-there.json"] {
            write(dir.path(), name, "start\n");
        }
        repo.commit_all("a map").unwrap();
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("bo");
        repo.add_worktree(&path, "work/bo", None).unwrap();
        let bo = Repo::discover_with_env(&path, hermetic_env()).unwrap();

        write(&path, "both.json", "bo\n");
        write(&path, "gone-here.json", "bo\n");
        write(&path, "new.json", "bo\n");
        std::fs::remove_file(path.join("map/gone-there.json")).unwrap();
        std::fs::write(path.join("code.txt"), "bo's work\n").unwrap();
        bo.commit_all("bo").unwrap();
        write(dir.path(), "both.json", "main\n");
        write(dir.path(), "gone-there.json", "main\n");
        write(dir.path(), "new.json", "main\n");
        std::fs::remove_file(dir.path().join("map/gone-here.json")).unwrap();
        repo.commit_all("main").unwrap();

        // Left to itself, the merge is undone.
        let outcome = repo.merge("work/bo", "Merge bo", squash).unwrap();
        assert!(matches!(outcome, MergeOutcome::Conflicts(files) if files.len() == 4));
        assert!(repo.status().unwrap().is_clean());

        let (outcome, mut taken) = repo
            .merge_taking("work/bo", "Merge bo", squash, "map")
            .unwrap();
        assert!(matches!(outcome, MergeOutcome::Merged(_)), "{outcome:?}");
        taken.sort();
        assert_eq!(
            taken,
            [
                "map/both.json",
                "map/gone-here.json",
                "map/gone-there.json",
                "map/new.json"
            ]
        );
        assert!(repo.status().unwrap().is_clean());
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();
        for name in ["map/both.json", "map/gone-here.json", "map/new.json"] {
            assert_eq!(read(name).as_deref(), Some("bo\n"), "{name}");
        }
        assert_eq!(read("map/gone-there.json"), None);
        assert!(read("code.txt").is_some());

        // A conflict anywhere else is still the human's or the lead's.
        write(&path, "both.json", "bo again\n");
        std::fs::write(path.join("a.txt"), "bo\n").unwrap();
        bo.commit_all("bo again").unwrap();
        write(dir.path(), "both.json", "main again\n");
        std::fs::write(dir.path().join("a.txt"), "main\n").unwrap();
        repo.commit_all("main again").unwrap();
        let (outcome, taken) = repo
            .merge_taking("work/bo", "Merge bo", squash, "map")
            .unwrap();
        assert!(matches!(outcome, MergeOutcome::Conflicts(_)));
        assert!(taken.is_empty());
        assert!(repo.status().unwrap().is_clean());
        assert_eq!(read("map/both.json").as_deref(), Some("main again\n"));
    }
}
