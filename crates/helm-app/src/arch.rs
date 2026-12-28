//! The architecture maps of the folders open in Helm.
//!
//! Each folder's map is in its repository (see `helm-arch`); this keeps what
//! was last read from there for the Arch tab, and which of the decisions
//! agents recorded through this Helm the human has yet to look at.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use helm_arch::Loaded;
use helm_core::ThreadId;
use helm_store::{ArchDecisionRecord, now_ms};

use crate::app_state::AppState;

/// What's known of one folder's map.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ArchState {
    #[default]
    Loading,
    /// Its checkout has no map.
    Untracked {
        /// The human's own checkout of the same repository, when this folder
        /// is another worktree and that one has a map.
        elsewhere: Option<PathBuf>,
    },
    Tracked(Arc<Loaded>),
}

#[derive(Default)]
struct Folder {
    /// Where its `.helm` is: the top of its checkout.
    home: Option<PathBuf>,
    /// Where the folder is in its checkout; empty when it's the top.
    within: PathBuf,
    state: ArchState,
    /// Being read now; and whether to read it again after, because something
    /// changed meanwhile.
    reading: Option<Task<()>>,
    again: bool,
}

pub struct Architecture {
    folders: HashMap<PathBuf, Folder>,
    decisions: HashMap<String, ArchDecisionRecord>,
    /// Threads that recorded something in the turn they're in.
    recorded: HashSet<ThreadId>,
}

struct ArchitectureGlobal(Entity<Architecture>);

impl Global for ArchitectureGlobal {}

/// The one `Architecture`, made on first use.
pub fn architecture(cx: &mut App) -> Entity<Architecture> {
    if let Some(global) = cx.try_global::<ArchitectureGlobal>() {
        return global.0.clone();
    }
    let decisions = AppState::global(cx)
        .store()
        .map(|store| store.load_arch_decisions())
        .transpose()
        .unwrap_or_else(|error| {
            tracing::error!("{error:#}; decisions all count as looked at");
            None
        })
        .unwrap_or_default();
    let entity = cx.new(|_| Architecture {
        folders: HashMap::new(),
        decisions: decisions
            .into_iter()
            .map(|decision| (decision.id.clone(), decision))
            .collect(),
        recorded: HashSet::new(),
    });
    cx.set_global(ArchitectureGlobal(entity.clone()));
    entity
}

impl Architecture {
    pub fn state(&self, folder: &Path) -> ArchState {
        self.folders
            .get(folder)
            .map(|folder| folder.state.clone())
            .unwrap_or_default()
    }

    /// A path on the map, relative to the folder; `None` when it's elsewhere
    /// in the checkout.
    pub fn path_in(&self, folder: &Path, path: &str) -> Option<String> {
        let within = &self.folders.get(folder)?.within;
        let inner = Path::new(path).strip_prefix(within).ok()?;
        Some(inner.to_string_lossy().into_owned()).filter(|inner| !inner.is_empty())
    }

    /// Reads a folder's map again.
    pub fn refresh(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let entry = self.folders.entry(folder.to_path_buf()).or_default();
        if entry.reading.is_some() {
            entry.again = true;
            return;
        }
        let path = folder.to_path_buf();
        entry.reading = Some(cx.spawn(async move |this, cx| {
            let folder = path.clone();
            let (home, within, state) = cx
                .background_executor()
                .spawn(async move { look(&folder) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(entry) = this.folders.get_mut(&path) else {
                    return;
                };
                entry.home = Some(home);
                entry.within = within;
                let changed = entry.state != state;
                entry.state = state;
                entry.reading = None;
                if std::mem::take(&mut entry.again) {
                    this.refresh(&path, cx);
                }
                if changed {
                    cx.notify();
                }
            });
        }));
    }

    /// Starts tracking a folder's checkout.
    pub fn start(&mut self, folder: &Path, cx: &mut Context<Self>) -> Task<io::Result<()>> {
        let path = folder.to_path_buf();
        cx.spawn(async move |this, cx| {
            let folder = path.clone();
            cx.background_executor()
                .spawn(async move { helm_arch::start(&helm_arch::home(&folder)) })
                .await?;
            let _ = this.update(cx, |this, cx| this.refresh(&path, cx));
            Ok(())
        })
    }

    /// An agent changed the map at `home`, perhaps by recording a decision.
    pub fn changed(
        &mut self,
        thread: ThreadId,
        home: &Path,
        decision: Option<(String, bool)>,
        cx: &mut Context<Self>,
    ) {
        self.recorded.insert(thread);
        if let Some((id, theirs)) = decision {
            let record = ArchDecisionRecord {
                id: id.clone(),
                thread: Some(thread),
                made_at: now_ms(),
                // The human needn't look over their own choice.
                reviewed_at: theirs.then(now_ms),
            };
            if let Some(store) = AppState::global(cx).store() {
                store.save_arch_decision(record.clone());
            }
            self.decisions.insert(id, record);
        }
        let folders: Vec<PathBuf> = self
            .folders
            .iter()
            .filter(|(_, folder)| folder.home.as_deref().is_none_or(|known| known == home))
            .map(|(path, _)| path.clone())
            .collect();
        for folder in folders {
            self.refresh(&folder, cx);
        }
        cx.notify();
    }

    /// Whether a thread recorded anything since this was last asked.
    pub fn take_recorded(&mut self, thread: ThreadId) -> bool {
        self.recorded.remove(&thread)
    }

    /// The thread that made a decision, if it was made here.
    pub fn decided_by(&self, id: &str) -> Option<ThreadId> {
        self.decisions.get(id)?.thread
    }

    /// Whether a decision waits for the human to look at it. Ones from
    /// elsewhere (a teammate's, or from before a fresh clone) don't.
    pub fn is_unreviewed(&self, id: &str) -> bool {
        self.decisions
            .get(id)
            .is_some_and(|decision| decision.reviewed_at.is_none())
    }

    /// How many decisions in a folder wait for the human. One that another
    /// replaced no longer does.
    pub fn unreviewed(&self, folder: &Path) -> usize {
        let Some(ArchState::Tracked(loaded)) = self.folders.get(folder).map(|entry| &entry.state)
        else {
            return 0;
        };
        let superseded = loaded.map.superseded();
        loaded
            .map
            .decisions
            .keys()
            .filter(|id| self.is_unreviewed(id) && !superseded.contains(id.as_str()))
            .count()
    }

    /// The human looked at a decision.
    pub fn review(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(decision) = self.decisions.get_mut(id) else {
            return;
        };
        let now = now_ms();
        decision.reviewed_at = Some(now);
        if let Some(store) = AppState::global(cx).store() {
            store.review_arch_decision(id, now);
        }
        cx.notify();
    }
}

/// Reads a folder's map from disk: its checkout, where the folder is in it,
/// and what's recorded there.
fn look(folder: &Path) -> (PathBuf, PathBuf, ArchState) {
    let home = helm_arch::home(folder);
    let within = real(folder)
        .strip_prefix(real(&home))
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let state = match helm_arch::load(&home) {
        Some(loaded) => ArchState::Tracked(Arc::new(loaded)),
        None => ArchState::Untracked {
            elsewhere: helm_git::Repo::discover(&home)
                .and_then(|repo| repo.main_worktree().ok())
                .filter(|main| real(main) != real(&home) && helm_arch::is_tracked(main)),
        },
    };
    (home, within, state)
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The checkout an agent in `folder` keeps the map of, if it has one. Blocks.
pub fn kept_by(folder: &Path) -> Option<PathBuf> {
    let home = helm_arch::home(folder);
    helm_arch::is_tracked(&home).then_some(home)
}
