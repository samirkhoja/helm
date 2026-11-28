//! Git for Helm, through the `git` CLI.
//!
//! Every call runs without prompts (`GIT_TERMINAL_PROMPT=0`), without taking
//! optional locks (`GIT_OPTIONAL_LOCKS=0`, so polling status never blocks an
//! agent's own git commands) and in the C locale, so output parses the same
//! everywhere. Functions block; callers run them off the UI thread.

mod files;
mod status;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub use files::{DirEntry, GrepHit, list_dir, read_text_file, resolve_within};
pub use status::{Change, FileChange, Status};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("git could not be run: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("{0}")]
    Git(String),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Which side of a file's changes to diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiffSide {
    /// Index against HEAD.
    Staged,
    /// Working tree against the index.
    Unstaged,
    /// A new file git does not track yet.
    Untracked,
}

/// What merging a branch did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Merged; the new commit's short hash.
    Merged(String),
    /// The branch has no commits the current branch lacks.
    UpToDate,
    /// The merge stopped on conflicts in these files and was undone.
    Conflicts(Vec<String>),
}

/// Files changed and lines added and removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffStat {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// One git worktree.
#[derive(Clone, Debug)]
pub struct Repo {
    root: PathBuf,
    env: Vec<(OsString, OsString)>,
}

/// The branch checked out in the worktree that contains `path`, with a
/// single git call (no [`Repo::discover`] first).
pub fn current_branch_at(path: &Path) -> Option<String> {
    Repo {
        root: path.to_path_buf(),
        env: Vec::new(),
    }
    .current_branch()
}

impl Repo {
    /// The worktree containing `path`, if it is inside one.
    pub fn discover(path: &Path) -> Option<Self> {
        Self::discover_with_env(path, Vec::new())
    }

    /// Like [`Repo::discover`], with extra environment for every git call.
    pub fn discover_with_env(path: &Path, env: Vec<(OsString, OsString)>) -> Option<Self> {
        let probe = Self {
            root: path.to_path_buf(),
            env,
        };
        let output = probe.run(&["rev-parse", "--show-toplevel"]).ok()?;
        let root = PathBuf::from(output.trim());
        Some(Self {
            root,
            env: probe.env,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn status(&self) -> Result<Status> {
        let porcelain = self.run_bytes(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ])?;
        let mut status = Status::parse(&porcelain)?;
        // Line counts are best-effort: a repository without commits has no HEAD.
        if let Ok(unstaged) = self.run_bytes(&["diff", "--numstat", "-z"]) {
            status.apply_numstat(&unstaged, false);
        }
        if let Ok(staged) = self.run_bytes(&["diff", "--cached", "--numstat", "-z"]) {
            status.apply_numstat(&staged, true);
        }
        Ok(status)
    }

    /// A unified diff of one file.
    pub fn file_diff(&self, path: &str, side: DiffSide) -> Result<String> {
        files::resolve_within(&self.root, path)?;
        match side {
            DiffSide::Staged => self.run(&["diff", "--cached", "--no-color", "--", path]),
            DiffSide::Unstaged => self.run(&["diff", "--no-color", "--", path]),
            DiffSide::Untracked => {
                // `--no-index` exits 1 when the files differ, which they always do.
                let output = self.output(&[
                    "diff",
                    "--no-color",
                    "--no-index",
                    "--",
                    null_device(),
                    path,
                ])?;
                match output.status.code() {
                    Some(0) | Some(1) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
                    _ => Err(failure(&output)),
                }
            }
        }
    }

    pub fn stage(&self, paths: &[String]) -> Result<()> {
        self.with_paths(&["add", "--"], paths)
    }

    pub fn stage_all(&self) -> Result<()> {
        self.run(&["add", "-A"]).map(drop)
    }

    pub fn unstage(&self, paths: &[String]) -> Result<()> {
        if self.run(&["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
            self.with_paths(&["restore", "--staged", "--"], paths)
        } else {
            // No commit yet: there is nothing to restore from.
            self.with_paths(&["rm", "--cached", "-q", "--"], paths)
        }
    }

    /// Commits what is staged and returns the new commit's short hash.
    pub fn commit(&self, message: &str) -> Result<String> {
        let message = message.trim();
        if message.is_empty() {
            return Err(Error::Invalid("Write a commit message first.".into()));
        }
        self.run(&["commit", "-m", message])?;
        Ok(self
            .run(&["rev-parse", "--short", "HEAD"])?
            .trim()
            .to_string())
    }

    /// Pushes the current branch, setting its upstream the first time.
    pub fn push(&self) -> Result<String> {
        let status = self.status()?;
        let branch = status.branch.clone().ok_or_else(|| {
            Error::Invalid("You're not on a branch, so there's nothing to push.".into())
        })?;
        if status.upstream.is_some() {
            self.run(&["push"])?;
            return Ok(format!("Pushed {branch}."));
        }
        let remote = self.push_remote(&branch)?;
        self.run(&["push", "--set-upstream", &remote, &branch])?;
        Ok(format!("Pushed {branch} to {remote}."))
    }

    /// The checked-out branch; `None` when HEAD is detached.
    pub fn current_branch(&self) -> Option<String> {
        let output = self
            .run(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()?;
        let branch = output.trim();
        (!branch.is_empty()).then(|| branch.to_string())
    }

    /// Whether the repository has a commit to branch from.
    pub fn has_commits(&self) -> bool {
        self.run(&["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
    }

    /// Creates a worktree at `path` on a new branch, starting from `base`
    /// (the current commit when `None`). The folder must not exist yet.
    pub fn add_worktree(&self, path: &Path, branch: &str, base: Option<&str>) -> Result<()> {
        if path.exists() {
            return Err(Error::Invalid(format!(
                "{} already exists.",
                path.display()
            )));
        }
        self.run(&["check-ref-format", "--branch", branch])
            .map_err(|_| Error::Invalid(format!("\"{branch}\" isn't a valid branch name.")))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path = path.to_string_lossy();
        self.run(&[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            &path,
            base.unwrap_or("HEAD"),
        ])
        .map(drop)
    }

    /// Removes a worktree Helm made. Without `force`, git refuses when it has
    /// changes that aren't committed.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        let path = path.to_string_lossy();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path);
        self.run(&args).map(drop)
    }

    /// The repository's main worktree (the human's checkout), from any of
    /// its worktrees.
    pub fn main_worktree(&self) -> Result<PathBuf> {
        let list = self.run(&["worktree", "list", "--porcelain"])?;
        list.lines()
            .find_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from)
            .ok_or_else(|| Error::Git("git listed no worktrees".into()))
    }

    /// Commits everything in the worktree, untracked files included.
    /// Returns the new commit's short hash, or `None` when there was nothing.
    pub fn commit_all(&self, message: &str) -> Result<Option<String>> {
        if self.status()?.is_clean() {
            return Ok(None);
        }
        self.stage_all()?;
        self.commit(message).map(Some)
    }

    /// Merges `branch` into the current branch: a merge commit, or one
    /// squashed commit. Refuses when the worktree has uncommitted changes,
    /// and undoes a merge that stops on conflicts.
    pub fn merge(&self, branch: &str, message: &str, squash: bool) -> Result<MergeOutcome> {
        let status = self.status()?;
        if status.staged().next().is_some() || status.unstaged().next().is_some() {
            return Err(Error::Invalid(format!(
                "{} has uncommitted changes; commit or stash them before merging.",
                self.root.display()
            )));
        }
        let ahead = self.run(&["rev-list", "--count", &format!("HEAD..{branch}")])?;
        if ahead.trim() == "0" {
            return Ok(MergeOutcome::UpToDate);
        }
        let merged = if squash {
            self.run(&["merge", "--squash", branch])
                .and_then(|_| self.run(&["commit", "-q", "-m", message]))
        } else {
            self.run(&["merge", "--no-ff", "-q", "-m", message, branch])
        };
        match merged {
            Ok(_) => Ok(MergeOutcome::Merged(
                self.run(&["rev-parse", "--short", "HEAD"])?
                    .trim()
                    .to_string(),
            )),
            Err(error) => {
                let conflicted: Vec<String> = self
                    .status()?
                    .conflicted()
                    .map(|file| file.path.clone())
                    .collect();
                // `merge --abort` undoes a merge; `reset --merge` a squash.
                if self.run(&["merge", "--abort"]).is_err() {
                    let _ = self.run(&["reset", "--merge"]);
                }
                if conflicted.is_empty() {
                    Err(error)
                } else {
                    Ok(MergeOutcome::Conflicts(conflicted))
                }
            }
        }
    }

    /// What `branch` changed since it forked from `base`, as a unified diff.
    pub fn diff_branch(&self, base: &str, branch: &str) -> Result<String> {
        self.run(&["diff", "--no-color", &format!("{base}...{branch}")])
    }

    /// Files and lines `branch` changed since it forked from `base`.
    pub fn diff_stat(&self, base: &str, branch: &str) -> Result<DiffStat> {
        let numstat = self.run(&["diff", "--numstat", &format!("{base}...{branch}")])?;
        let mut stat = DiffStat::default();
        for line in numstat.lines() {
            let mut parts = line.split('\t');
            let (added, removed) = (parts.next(), parts.next());
            stat.files += 1;
            // Binary files show "-".
            stat.added += added.and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
            stat.removed += removed.and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        }
        Ok(stat)
    }

    /// Changes not committed yet (tracked files), as a unified diff.
    pub fn diff_uncommitted(&self) -> Result<String> {
        if self.has_commits() {
            self.run(&["diff", "--no-color", "HEAD"])
        } else {
            self.run(&["diff", "--no-color", "--cached"])
        }
    }

    /// Tracked and untracked (not ignored) files, relative to the root.
    pub fn list_files(&self) -> Result<Vec<String>> {
        let bytes = self.run_bytes(&[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])?;
        let mut files: Vec<String> = bytes
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Case-insensitive fixed-string search over tracked and untracked files.
    pub fn grep(&self, query: &str, limit: usize) -> Result<Vec<GrepHit>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let output = self.output(&[
            "grep",
            "-z",
            "-n",
            "-I",
            "-i",
            "-F",
            "--untracked",
            "-e",
            query,
        ])?;
        match output.status.code() {
            // 1 means no matches.
            Some(1) => Ok(Vec::new()),
            Some(0) => Ok(files::parse_grep(&output.stdout, limit)),
            _ => Err(failure(&output)),
        }
    }

    fn push_remote(&self, branch: &str) -> Result<String> {
        for key in [
            format!("branch.{branch}.pushRemote"),
            "remote.pushDefault".to_string(),
            format!("branch.{branch}.remote"),
        ] {
            if let Ok(value) = self.run(&["config", "--get", &key]) {
                let value = value.trim();
                if !value.is_empty() {
                    return Ok(value.to_string());
                }
            }
        }
        let remotes: Vec<String> = self
            .run(&["remote"])?
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        match remotes.as_slice() {
            [] => Err(Error::Invalid(
                "This repository has no remote to push to.".into(),
            )),
            [only] => Ok(only.clone()),
            _ if remotes.iter().any(|remote| remote == "origin") => Ok("origin".into()),
            _ => Err(Error::Invalid(
                "This repository has several remotes; set the branch's upstream first.".into(),
            )),
        }
    }

    fn with_paths(&self, command: &[&str], paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        for path in paths {
            files::resolve_within(&self.root, path)?;
        }
        let mut args: Vec<&str> = command.to_vec();
        args.extend(paths.iter().map(String::as_str));
        self.run(&args).map(drop)
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        self.run_bytes(args)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn run_bytes(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = self.output(args)?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(failure(&output))
        }
    }

    fn output(&self, args: &[&str]) -> Result<Output> {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null());
        Ok(command.output()?)
    }
}

fn failure(output: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let message = stderr
        .strip_prefix("fatal: ")
        .or_else(|| stderr.strip_prefix("error: "))
        .unwrap_or(&stderr)
        .to_string();
    Error::Git(if message.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        message
    })
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

#[cfg(test)]
mod tests;
