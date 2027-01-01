//! Finds the [`Moment`]s in past sessions: where the human picked an option,
//! approved a plan or sent it back, or typed what they wanted.
//!
//! This runs on the human's computer and uses no model. It only ever reads:
//! Claude Code's sessions in `~/.claude/projects`, Codex's in
//! `~/.codex/sessions`, and what Helm itself keeps. Tool output, text the
//! apps added, sessions where another agent did the talking and sessions in
//! temporary folders are left out, and [`secrets`] takes out what looks like
//! a key, a password or an address.

mod claude;
mod codex;
mod helm;
mod said;
pub mod secrets;
mod when;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use helm_core::cto::Moment;

pub use helm::{from_board, from_decisions, from_thread};

/// How many files are read at once.
const READERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum App {
    Claude,
    Codex,
}

/// Where the agents keep their sessions.
#[derive(Clone, Debug)]
pub struct Places {
    /// Claude Code's `projects` folder.
    pub claude: PathBuf,
    /// Codex's own folder, with `sessions` and `archived_sessions` in it.
    pub codex: PathBuf,
    /// Where Helm runs the agents that learn from all this. What was said to
    /// them is no news.
    pub skip: Option<PathBuf>,
}

impl Places {
    /// The usual ones, or where these apps' own variables point.
    pub fn new(home: &Path) -> Self {
        let named = |name: &str| std::env::var_os(name).map(PathBuf::from);
        Self {
            claude: named("CLAUDE_CONFIG_DIR")
                .unwrap_or_else(|| home.join(".claude"))
                .join("projects"),
            codex: named("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            skip: None,
        }
    }
}

/// How a session file looked when it was last read. One that looks the same
/// isn't read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub size: u64,
    pub modified: i64,
}

/// What reading the sessions gave.
#[derive(Clone, Debug, Default)]
pub struct Read {
    pub moments: Vec<Moment>,
    /// The files that were read, to be passed over next time.
    pub marks: Vec<(PathBuf, Mark)>,
    /// Files that couldn't be read.
    pub failed: usize,
}

/// Reads every session that's new or has grown since `marks`. `ours` are the
/// sessions Helm started: it has those itself, and knows which were agents
/// talking to each other. Setting `stop` ends it early.
pub fn read(
    places: &Places,
    marks: &HashMap<PathBuf, Mark>,
    ours: &HashSet<String>,
    stop: &AtomicBool,
) -> Read {
    let mut files = Vec::new();
    for folder in folders_in(&places.claude) {
        // Only the sessions themselves: folders in here are what their
        // subagents said to each other.
        sessions_in(&folder, App::Claude, &mut files);
    }
    let mut folders = vec![
        places.codex.join("sessions"),
        places.codex.join("archived_sessions"),
    ];
    while let Some(folder) = folders.pop() {
        sessions_in(&folder, App::Codex, &mut files);
        folders.extend(folders_in(&folder));
    }
    files.retain(|(path, _, mark)| marks.get(path) != Some(mark));
    // The largest first, so that none is left running alone at the end.
    files.sort_by_key(|(_, _, mark)| std::cmp::Reverse(mark.size));

    let next = AtomicUsize::new(0);
    let read = Mutex::new(Read::default());
    let projects = Projects {
        known: Mutex::default(),
        skip: places.skip.clone(),
    };
    std::thread::scope(|scope| {
        for _ in 0..READERS.min(files.len()) {
            scope.spawn(|| {
                while let Some((path, app, mark)) = files.get(next.fetch_add(1, Ordering::Relaxed))
                {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let found = File::open(path).and_then(|file| {
                        let lines = Lines::new(file, stop);
                        match app {
                            App::Claude => claude::moments(lines, ours, &projects),
                            App::Codex => codex::moments(lines, ours, &projects),
                        }
                    });
                    let mut read = read.lock().unwrap_or_else(|e| e.into_inner());
                    match found {
                        Ok(moments) => {
                            read.moments.extend(moments.into_iter().map(finish));
                            read.marks.push((path.clone(), *mark));
                        }
                        // Stopped half way: it's read whole next time.
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => {
                            tracing::warn!(%error, "a session couldn't be read");
                            read.failed += 1;
                        }
                    }
                }
            });
        }
    });
    let mut read = read.into_inner().unwrap_or_else(|e| e.into_inner());
    // Going back in a conversation, or forking it, copies its messages.
    let mut seen = HashSet::new();
    read.moments
        .sort_by(|a, b| (a.at, &a.id).cmp(&(b.at, &b.id)));
    read.moments.retain(|moment| seen.insert(moment.id.clone()));
    read
}

/// What every moment goes through before anyone sees it. Secrets go first:
/// half of a key, cut short, no longer looks like one.
fn finish(mut moment: Moment) -> Moment {
    moment.each_text(|text| *text = secrets::removed(text));
    moment.trimmed()
}

fn folders_in(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn sessions_in(folder: &Path, app: App, files: &mut Vec<(PathBuf, App, Mark)>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|kind| kind != "jsonl") {
            continue;
        }
        let Some(info) = entry.metadata().ok().filter(|info| info.is_file()) else {
            continue;
        };
        let modified = info
            .modified()
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis() as i64);
        files.push((
            path,
            app,
            Mark {
                size: info.len(),
                modified,
            },
        ));
    }
}

/// The lines of a session, one at a time: some sessions are hundreds of
/// megabytes, most of it tool output.
struct Lines<'a, R> {
    reader: BufReader<R>,
    line: Vec<u8>,
    stop: &'a AtomicBool,
}

impl<'a, R: io::Read> Lines<'a, R> {
    fn new(source: R, stop: &'a AtomicBool) -> Self {
        Self {
            reader: BufReader::with_capacity(1 << 20, source),
            line: Vec::new(),
            stop,
        }
    }

    /// The next line, or `None` at the end.
    fn next(&mut self) -> io::Result<Option<&str>> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.line.clear();
            if self.reader.read_until(b'\n', &mut self.line)? == 0 {
                return Ok(None);
            }
            // A session being written to can end in half a character.
            if std::str::from_utf8(&self.line).is_ok() {
                break;
            }
        }
        Ok(std::str::from_utf8(&self.line).ok())
    }
}

/// Which project a session's folder belongs to, remembered: sessions have the
/// same few folders over and over.
struct Projects {
    known: Mutex<HashMap<String, Option<String>>>,
    skip: Option<PathBuf>,
}

impl Projects {
    /// The project's folder, or `None` for a session that isn't about one.
    fn of(&self, cwd: &str) -> Option<String> {
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        known
            .entry(cwd.to_string())
            .or_insert_with(|| {
                let cwd = Path::new(cwd);
                let skipped = self.skip.as_ref().is_some_and(|skip| cwd.starts_with(skip));
                (!skipped).then(|| project_of(cwd)).flatten()
            })
            .clone()
    }
}

/// The repository a folder is in, however deep, and for a worktree the one it
/// was made from. The folder itself when it's in none, or is gone.
pub fn project_of(cwd: &Path) -> Option<String> {
    if !cwd.is_absolute() || is_temporary(cwd) {
        return None;
    }
    let as_text = |path: &Path| Some(path.to_string_lossy().into_owned());
    // Claude Code keeps its worktrees inside the project.
    let parts: Vec<Component<'_>> = cwd.components().collect();
    if let Some(at) = parts
        .windows(2)
        .position(|pair| pair[0].as_os_str() == ".claude" && pair[1].as_os_str() == "worktrees")
    {
        return project_of(&parts[..at].iter().collect::<PathBuf>());
    }
    for folder in cwd.ancestors() {
        let git = folder.join(".git");
        if git.is_dir() {
            return as_text(folder);
        }
        // In a worktree it's a file: "gitdir: <project>/.git/worktrees/<name>".
        if let Ok(pointer) = std::fs::read_to_string(&git) {
            let main = pointer
                .trim()
                .strip_prefix("gitdir:")
                .map(|at| PathBuf::from(at.trim()))
                .and_then(|at| {
                    at.ancestors()
                        .find(|folder| folder.file_name().is_some_and(|name| name == ".git"))
                        .and_then(Path::parent)
                        .map(Path::to_path_buf)
                });
            return as_text(main.as_deref().unwrap_or(folder));
        }
    }
    as_text(cwd)
}

/// Tests and trials run in these; nothing there was decided for real.
fn is_temporary(path: &Path) -> bool {
    const TEMPORARY: &[&str] = &[
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ];
    TEMPORARY.iter().any(|folder| path.starts_with(folder))
        || path.starts_with(std::env::temp_dir())
}
