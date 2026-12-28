//! The files a repository's architecture is kept in.
//!
//! ```text
//! .helm/arch/arch.json              says the repository is tracked
//! .helm/arch/components/<id>.json
//! .helm/arch/flows/<id>.json
//! .helm/arch/diagrams/<id>.json
//! .helm/arch/decisions/<id>.json
//! ```
//!
//! They're committed with the code, so each checkout and worktree has the map
//! of what's in it. One item to a file, always written the same way, keeps
//! diffs small and lets branches that touch different things merge.
//!
//! Agents reach the files only through [`call`]. A repository's content isn't
//! trusted: ids can't leave the folder, nothing here follows a link, and a
//! file that doesn't parse is reported and left out.
//!
//! Functions block; callers run them off the UI thread.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use helm_core::arch::{self, ArchMap, Touched, is_id};
use helm_core::swarm::ToolReply;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where the files are, relative to the repository.
pub const FOLDER: &str = ".helm/arch";
/// The file whose presence means the repository is tracked.
const MARKER: &str = "arch.json";
/// The format this Helm writes. A newer one is shown but not changed.
const VERSION: u32 = 1;

const COMPONENTS: &str = "components";
const FLOWS: &str = "flows";
const DECISIONS: &str = "decisions";
const DIAGRAMS: &str = "diagrams";

/// The largest file read, and the most in one folder.
const MAX_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 5000;

/// One change at a time: agents sharing a folder read the map, change it and
/// write it back.
static WRITING: Mutex<()> = Mutex::new(());

/// Keeps agents from changing any map while it's held, for git work that
/// needs the files to stay as they are.
pub fn hold_still() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Serialize, Deserialize)]
struct Marker {
    version: u32,
    #[serde(default)]
    about: String,
}

/// What's recorded in one checkout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub map: ArchMap,
    /// Files that can't be used, paths that aren't there, and what doesn't
    /// add up on the map.
    pub problems: Vec<String>,
    /// Components none of whose files are there any more.
    pub gone: BTreeSet<String>,
    /// A newer Helm wrote it, so this one only shows it.
    pub newer: bool,
}

/// The folder `.helm` goes in for an agent working in `folder`: the top of
/// its checkout, or `folder` itself outside git.
pub fn home(folder: &Path) -> PathBuf {
    helm_git::Repo::discover(folder)
        .map(|repo| repo.root().to_path_buf())
        .unwrap_or_else(|| folder.to_path_buf())
}

/// Whether the checkout at `home` has a map.
pub fn is_tracked(home: &Path) -> bool {
    marker(home).is_ok_and(|marker| marker.is_some())
}

/// Starts tracking the checkout at `home`. Does nothing if it's tracked.
pub fn start(home: &Path) -> io::Result<()> {
    let _writing = hold_still();
    if marker(home)?.is_some() {
        return Ok(());
    }
    let folder = folder(home, None, true)?;
    save(
        &folder.join(MARKER),
        &Marker {
            version: VERSION,
            about: "The architecture map and decisions in Helm's Arch tab. Agents keep them up \
                    to date with Helm's tools."
                .into(),
        },
    )
}

/// Reads the map of the checkout at `home`; `None` when it isn't tracked.
pub fn load(home: &Path) -> Option<Loaded> {
    let marker = match marker(home) {
        Ok(marker) => marker?,
        Err(error) => {
            return Some(Loaded {
                problems: vec![format!("{MARKER}: {error}")],
                // Whatever it is, don't write over it.
                newer: true,
                ..Loaded::default()
            });
        }
    };
    let mut problems = Vec::new();
    let map = ArchMap {
        components: read_all(home, COMPONENTS, &mut problems),
        flows: read_all(home, FLOWS, &mut problems),
        decisions: read_all(home, DECISIONS, &mut problems),
        diagrams: read_all(home, DIAGRAMS, &mut problems),
    };
    problems.extend(map.problems());
    let mut gone = BTreeSet::new();
    for (id, component) in &map.components {
        let missing: Vec<&String> = component
            .paths
            .iter()
            .filter(|path| !helm_git::resolve_within(home, path).is_ok_and(|path| path.exists()))
            .collect();
        for path in &missing {
            problems.push(format!("Component {id}: {path} doesn't exist."));
        }
        if !missing.is_empty() && missing.len() == component.paths.len() {
            gone.insert(id.clone());
        }
    }
    Some(Loaded {
        map,
        problems,
        gone,
        newer: marker.version > VERSION,
    })
}

/// What a tool call did.
#[derive(Clone, Debug, PartialEq)]
pub struct Called {
    pub reply: ToolReply,
    /// It changed the files.
    pub changed: bool,
    /// The decision it recorded, and whether it's the human's own.
    pub decision: Option<(String, bool)>,
}

/// Runs one of the architecture tools for `agent` ("Claude Code") on the
/// checkout at `home`.
pub fn call(home: &Path, agent: &str, tool: &str, args: &Value) -> Called {
    let (result, decision) = match tool {
        arch::READ => (read(home, args), None),
        arch::UPDATE => (update(home, args), None),
        arch::DIAGRAM => (diagram(home, args), None),
        arch::DECIDE => match decide(home, agent, args) {
            Ok((id, theirs)) => (Ok(format!("Recorded as {id}.")), Some((id, theirs))),
            Err(error) => (Err(error), None),
        },
        _ => (Err(format!("There's no tool called {tool}.")), None),
    };
    Called {
        changed: result.is_ok() && tool != arch::READ,
        reply: match result {
            Ok(text) => ToolReply::ok(text),
            Err(text) => ToolReply::error(text),
        },
        decision,
    }
}

fn read(home: &Path, args: &Value) -> Result<String, String> {
    let loaded = load(home).ok_or_else(untracked)?;
    let value = arch::read(&loaded.map, args, &loaded.problems)?;
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

fn update(home: &Path, args: &Value) -> Result<String, String> {
    let _writing = hold_still();
    let loaded = to_change(home)?;
    let (map, touched) = arch::update(&loaded.map, args)?;
    write(home, &map, &touched).map_err(not_saved)?;
    let mut text = String::from("Saved.");
    // A part that changed may have changed what a diagram says about it.
    let shown: BTreeSet<&str> = touched
        .iter()
        .filter_map(|item| match item {
            Touched::Component(id) if loaded.map.components.contains_key(id) => Some(id),
            _ => None,
        })
        .flat_map(|id| {
            map.diagrams
                .iter()
                .filter(move |(_, diagram)| diagram.components().any(|component| component == id))
                .map(|(diagram, _)| diagram.as_str())
        })
        .collect();
    if !shown.is_empty() {
        let shown: Vec<&str> = shown.into_iter().collect();
        text.push_str(&format!(
            " Check that these diagrams still hold: {}.",
            shown.join(", ")
        ));
    }
    let left = map.problems();
    if !left.is_empty() {
        text.push_str(" Still to fix:\n- ");
        text.push_str(&left.join("\n- "));
    }
    Ok(text)
}

fn diagram(home: &Path, args: &Value) -> Result<String, String> {
    let _writing = hold_still();
    let loaded = to_change(home)?;
    let (map, touched) = arch::diagram(&loaded.map, args)?;
    write(home, &map, &BTreeSet::from([touched])).map_err(not_saved)?;
    Ok("Saved. It's on the Arch tab's Diagrams page.".into())
}

fn decide(home: &Path, agent: &str, args: &Value) -> Result<(String, bool), String> {
    let _writing = hold_still();
    let loaded = to_change(home)?;
    let random = ulid::Ulid::generate().to_string();
    let suffix = &random[random.len() - 6..];
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default();
    let (map, id) = arch::decide(&loaded.map, args, agent, now, suffix)?;
    write(home, &map, &BTreeSet::from([Touched::Decision(id.clone())])).map_err(not_saved)?;
    let overruled = map.decisions[&id].overruled;
    Ok((id, overruled))
}

fn to_change(home: &Path) -> Result<Loaded, String> {
    let loaded = load(home).ok_or_else(untracked)?;
    if loaded.newer {
        return Err("This map was written by a newer Helm, so this one can't change it.".into());
    }
    Ok(loaded)
}

fn untracked() -> String {
    "This checkout has no architecture map. The human can start one from Helm's Arch tab.".into()
}

fn not_saved(error: io::Error) -> String {
    format!("Helm couldn't save that: {error}")
}

fn marker(home: &Path) -> io::Result<Option<Marker>> {
    let folder = match folder(home, None, false) {
        Ok(folder) => folder,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(folder.join(MARKER)) {
        Ok(_) => parse(&folder.join(MARKER)).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The architecture folder, or `inner` in it, made if asked to. Each step
/// down must be a real folder: a link could lead out of the repository.
fn folder(home: &Path, inner: Option<&str>, make: bool) -> io::Result<PathBuf> {
    let mut path = home.to_path_buf();
    for part in FOLDER.split('/').chain(inner) {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} isn't a folder",
                    path.strip_prefix(home).unwrap_or(&path).display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && make => {
                fs::create_dir(&path)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

/// Every item in one folder, by id.
fn read_all<T: DeserializeOwned>(
    home: &Path,
    inner: &str,
    problems: &mut Vec<String>,
) -> std::collections::BTreeMap<String, T> {
    let entries = match folder(home, Some(inner), false).and_then(fs::read_dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                problems.push(format!("{inner}: {error}"));
            }
            return Default::default();
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    names.sort();
    if names.len() > MAX_FILES {
        problems.push(format!(
            "{inner} holds {} files; only the last {MAX_FILES} are read.",
            names.len()
        ));
        names.drain(..names.len() - MAX_FILES);
    }
    let mut items = std::collections::BTreeMap::new();
    for name in names {
        let id = name.trim_end_matches(".json");
        let item = if is_id(id) {
            folder(home, Some(inner), false).and_then(|folder| parse(&folder.join(&name)))
        } else {
            Err(io::Error::other("its name isn't an id"))
        };
        match item {
            Ok(item) => {
                items.insert(id.to_string(), item);
            }
            Err(error) => problems.push(format!("{inner}/{name} can't be used: {error}.")),
        }
    }
    items
}

fn parse<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    if metadata.len() > MAX_BYTES {
        return Err(io::Error::other("it's too large"));
    }
    let text = fs::read_to_string(path)?;
    if text.lines().any(|line| line.starts_with("<<<<<<< ")) {
        return Err(io::Error::other("it has merge conflicts; write it again"));
    }
    serde_json::from_str(&text).map_err(|_| io::Error::other("it isn't what Helm writes"))
}

/// Writes the items that changed, or deletes the ones no longer on the map.
/// New contents are all on disk before any of them takes its place.
fn write(home: &Path, map: &ArchMap, touched: &BTreeSet<Touched>) -> io::Result<()> {
    let mut placed = Vec::new();
    let mut removed = Vec::new();
    for item in touched {
        let (inner, id, text) = match item {
            Touched::Component(id) => (COMPONENTS, id, map.components.get(id).map(text)),
            Touched::Flow(id) => (FLOWS, id, map.flows.get(id).map(text)),
            Touched::Decision(id) => (DECISIONS, id, map.decisions.get(id).map(text)),
            Touched::Diagram(id) => (DIAGRAMS, id, map.diagrams.get(id).map(text)),
        };
        let path = folder(home, Some(inner), true)?.join(format!("{id}.json"));
        match text {
            Some(text) => {
                let draft = write_draft(&path, &text?)?;
                placed.push((draft, path));
            }
            None => removed.push(path),
        }
    }
    for (draft, path) in placed {
        fs::rename(draft, path)?;
    }
    for path in removed {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let draft = write_draft(path, &text(value)?)?;
    fs::rename(draft, path)
}

/// Writes what will take `path`'s place, next to it. What was there under
/// that name goes first: it can be a link the repository came with, and
/// writing through one could change a file anywhere.
fn write_draft(path: &Path, text: &str) -> io::Result<PathBuf> {
    let draft = path.with_extension("tmp");
    match fs::remove_file(&draft) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&draft)?;
    file.write_all(text.as_bytes())?;
    Ok(draft)
}

fn text(value: &impl Serialize) -> io::Result<String> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests;
