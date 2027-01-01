//! The command palette (⌘K / ⌘P).
//!
//! The query's first character picks what it searches: nothing for threads
//! and actions, `>` for actions, `/` for file names, `?` for file contents.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::ThreadId;
use helm_git::Repo;

use crate::items::icon;
use crate::theme::palette;

const MAX_RESULTS: usize = 200;
const GREP_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    NewThread,
    NewSwarm,
    OpenSettings,
    OpenProject,
    ToggleSidebar,
    ToggleRail,
    ShowChanges,
    ShowFiles,
    ShowArch,
    ArchFull,
    ShowBoard,
    ShowCto,
    NewIssue,
    StopTurn,
    About,
}

const ACTIONS: &[(PaletteAction, &str, IconName)] = &[
    (PaletteAction::NewThread, "New thread", IconName::SquarePen),
    (PaletteAction::NewSwarm, "New swarm…", IconName::UsersRound),
    (
        PaletteAction::OpenSettings,
        "Agents and harnesses…",
        IconName::Blocks,
    ),
    (
        PaletteAction::OpenProject,
        "Open project…",
        IconName::FolderPlus,
    ),
    (
        PaletteAction::ShowChanges,
        "Show changes",
        IconName::GitBranch,
    ),
    (PaletteAction::ShowFiles, "Show files", IconName::FolderOpen),
    (
        PaletteAction::ShowArch,
        "Show architecture",
        IconName::Network,
    ),
    (
        PaletteAction::ArchFull,
        "Architecture full screen",
        IconName::Expand,
    ),
    (PaletteAction::ShowBoard, "Show board", IconName::ListChecks),
    (PaletteAction::ShowCto, "Show Delegate", IconName::Compass),
    (PaletteAction::NewIssue, "New issue", IconName::Plus),
    (
        PaletteAction::ToggleSidebar,
        "Toggle sidebar",
        IconName::PanelLeft,
    ),
    (
        PaletteAction::ToggleRail,
        "Toggle rail",
        IconName::PanelRight,
    ),
    (
        PaletteAction::StopTurn,
        "Stop the running turn",
        IconName::CircleStop,
    ),
    (PaletteAction::About, "About Helm", IconName::Info),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteTarget {
    Thread(ThreadId),
    Action(PaletteAction),
    File { path: String, line: Option<u32> },
}

pub enum PaletteEvent {
    Pick(PaletteTarget),
    Dismiss,
}

/// A thread as the palette lists it.
pub struct PaletteThread {
    pub id: ThreadId,
    pub title: String,
    pub detail: String,
}

struct Row {
    label: String,
    /// Muted text after the label: a thread's project, a file's folder, or a
    /// search hit's location.
    detail: Option<String>,
    /// Draw the label in the code font (search hits).
    mono: bool,
    icon: IconName,
    target: PaletteTarget,
}

pub struct Palette {
    state: Entity<CommandState>,
    threads: Vec<PaletteThread>,
    repo: Option<Repo>,
    files: Option<Vec<String>>,
    query: String,
    rows: Vec<Row>,
    notice: Option<String>,
    grep_generation: u64,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(
        threads: Vec<PaletteThread>,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        let mut palette = Self {
            state,
            threads,
            repo: None,
            files: None,
            query: String::new(),
            rows: Vec::new(),
            notice: None,
            grep_generation: 0,
            _tasks: Vec::new(),
        };
        if let Some(root) = root {
            let task = cx.spawn(async move |this, cx| {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        let repo = Repo::discover(&root)?;
                        let files = repo.list_files().ok()?;
                        Some((repo, files))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some((repo, files)) = found {
                        this.repo = Some(repo);
                        this.files = Some(files);
                    }
                    this.refresh(cx);
                });
            });
            palette._tasks.push(task);
        }
        palette.refresh(cx);
        palette
    }

    /// Puts `query` in the search field, as if typed (the rail's "Open a
    /// file…" starts a `/` file search this way).
    pub fn type_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.set_query(query.clone(), window, cx));
        self.set_query(&query, cx);
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query.to_string();
            self.refresh(cx);
        }
    }

    /// Rebuilds the result rows for the current query.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        let query = self.query.trim_start().to_string();
        let query = query.as_str();
        self.rows = if let Some(rest) = query.strip_prefix('>') {
            self.action_rows(rest.trim())
        } else if let Some(rest) = query.strip_prefix('/') {
            self.file_rows(rest.trim())
        } else if let Some(rest) = query.strip_prefix('?') {
            self.start_grep(rest.trim().to_string(), cx);
            Vec::new()
        } else {
            let mut rows = self.thread_rows(query.trim());
            rows.extend(self.action_rows(query.trim()));
            rows
        };
        cx.notify();
    }

    fn thread_rows(&self, query: &str) -> Vec<Row> {
        let mut scored: Vec<(i64, &PaletteThread)> = self
            .threads
            .iter()
            .filter_map(|thread| {
                let haystack = format!("{} {}", thread.title, thread.detail);
                fuzzy_score(query, &haystack).map(|score| (score, thread))
            })
            .collect();
        scored.sort_by_key(|(score, _)| -score);
        scored
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(_, thread)| Row {
                label: thread.title.clone(),
                detail: Some(thread.detail.clone()),
                mono: false,
                icon: IconName::MessageSquare,
                target: PaletteTarget::Thread(thread.id),
            })
            .collect()
    }

    fn action_rows(&self, query: &str) -> Vec<Row> {
        ACTIONS
            .iter()
            .filter(|(_, label, _)| fuzzy_score(query, label).is_some())
            .map(|(action, label, icon)| Row {
                label: (*label).to_string(),
                detail: None,
                mono: false,
                icon: *icon,
                target: PaletteTarget::Action(action.clone()),
            })
            .collect()
    }

    fn file_rows(&mut self, query: &str) -> Vec<Row> {
        let Some(files) = &self.files else {
            self.notice = Some(if self.repo.is_none() {
                "File search needs a git repository.".into()
            } else {
                "Listing files…".into()
            });
            return Vec::new();
        };
        let mut scored: Vec<(i64, &String)> = files
            .iter()
            .filter_map(|path| fuzzy_score(query, path).map(|score| (score, path)))
            .collect();
        scored.sort_by(|(a, path_a), (b, path_b)| b.cmp(a).then(path_a.len().cmp(&path_b.len())));
        scored
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(_, path)| {
                let (dir, name) = match path.rsplit_once('/') {
                    Some((dir, name)) => (Some(dir.to_string()), name.to_string()),
                    None => (None, path.clone()),
                };
                Row {
                    label: name,
                    detail: dir,
                    mono: false,
                    icon: IconName::FileText,
                    target: PaletteTarget::File {
                        path: path.clone(),
                        line: None,
                    },
                }
            })
            .collect()
    }

    fn start_grep(&mut self, query: String, cx: &mut Context<Self>) {
        self.grep_generation += 1;
        let generation = self.grep_generation;
        if query.chars().count() < 2 {
            self.notice = Some("Type at least two characters to search file contents.".into());
            return;
        }
        let Some(repo) = self.repo.clone() else {
            self.notice = Some("Content search needs a git repository.".into());
            return;
        };
        self.notice = Some("Searching…".into());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GREP_DELAY).await;
            if this
                .update(cx, |this, _| this.grep_generation != generation)
                .unwrap_or(true)
            {
                return;
            }
            let hits = cx
                .background_executor()
                .spawn(async move { repo.grep(&query, 100) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.grep_generation != generation {
                    return;
                }
                match hits {
                    Ok(hits) if hits.is_empty() => this.notice = Some("No matches.".into()),
                    Ok(hits) => {
                        this.notice = None;
                        this.rows = hits
                            .into_iter()
                            .map(|hit| Row {
                                label: hit.text.trim().to_string(),
                                detail: Some(format!(
                                    "{}:{}",
                                    hit.path.rsplit('/').next().unwrap_or(&hit.path),
                                    hit.line
                                )),
                                mono: true,
                                icon: IconName::TextSearch,
                                target: PaletteTarget::File {
                                    path: hit.path,
                                    line: Some(hit.line),
                                },
                            })
                            .collect();
                    }
                    Err(error) => this.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn confirm(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(row) {
            cx.emit(PaletteEvent::Pick(row.target.clone()));
        }
    }
}

impl Render for Palette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items: Vec<CommandItem> = self
            .rows
            .iter()
            .map(|row| {
                let (label, detail, mono, icon_name) =
                    (row.label.clone(), row.detail.clone(), row.mono, row.icon);
                CommandItem::new().label(label.clone()).child(move |_, cx| {
                    let mono_font = cx.theme().mono_font_family.clone();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(icon(icon_name).text_color(palette::subtle()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(palette::text())
                                .when(mono, |label| {
                                    label.flex_1().text_sm().font_family(mono_font)
                                })
                                .when(!mono, |label| label.flex_shrink_0().max_w(px(360.)))
                                .child(label.clone()),
                        )
                        .children(detail.clone().map(|detail| {
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(palette::subtle())
                                .when(mono, |detail| detail.flex_shrink_0().max_w(px(220.)))
                                .child(detail)
                        }))
                })
            })
            .collect();
        let this = cx.entity().downgrade();
        let on_query = {
            let this = this.clone();
            move |query: &str, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |palette, cx| palette.set_query(query, cx));
            }
        };
        let on_confirm = {
            let this = this.clone();
            move |path: IndexPath, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |palette, cx| palette.confirm(path.row, cx));
            }
        };
        let on_cancel = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |_, cx| cx.emit(PaletteEvent::Dismiss));
        };
        let notice: SharedString = self
            .notice
            .clone()
            .unwrap_or_else(|| "No matches.".into())
            .into();

        v_flex()
            .w(px(640.))
            .rounded_xl()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .shadow_lg()
            .overflow_hidden()
            .child(
                Command::new(&self.state)
                    .items(items)
                    .filterable(false)
                    .placeholder("Search threads · > actions · / files · ? text in files")
                    .max_h(px(440.))
                    .bordered(false)
                    .on_query(on_query)
                    .on_confirm(on_confirm)
                    .on_cancel(on_cancel)
                    .empty(move |_, _, _| {
                        div()
                            .px_4()
                            .py_3()
                            .text_sm()
                            .text_color(palette::subtle())
                            .child(notice.clone())
                    }),
            )
    }
}

/// Case-insensitive subsequence match. Higher is better: runs of adjacent
/// characters and matches at word or path boundaries score more.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let haystack: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = haystack.iter().flat_map(|c| c.to_lowercase()).collect();
    if lower.len() != haystack.len() {
        // Unusual case mappings: fall back to a plain substring check.
        return candidate
            .to_lowercase()
            .contains(&query.to_lowercase())
            .then_some(1);
    }
    let mut score = 0i64;
    let mut position = 0usize;
    let mut previous: Option<usize> = None;
    for wanted in query.chars().flat_map(|c| c.to_lowercase()) {
        if wanted == ' ' {
            continue;
        }
        let found = (position..lower.len()).find(|&index| lower[index] == wanted)?;
        score += 1;
        if previous.is_some_and(|previous| previous + 1 == found) {
            score += 5;
        }
        let boundary = found == 0
            || matches!(haystack[found - 1], '/' | '_' | '-' | '.' | ' ')
            || (haystack[found].is_uppercase() && haystack[found - 1].is_lowercase());
        if boundary {
            score += 8;
        }
        previous = Some(found);
        position = found + 1;
    }
    // Prefer shorter candidates, and matches in the last path segment.
    score -= (haystack.len() / 16) as i64;
    if let Some(slash) = candidate.rfind('/')
        && previous.is_some_and(|last| last > slash)
    {
        score += 4;
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::fuzzy_score;

    #[test]
    fn matches_subsequences_case_insensitively() {
        assert!(fuzzy_score("mrs", "src/main.rs").is_some());
        assert!(fuzzy_score("MAIN", "src/main.rs").is_some());
        assert!(fuzzy_score("xyz", "src/main.rs").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn prefers_boundaries_and_runs() {
        let contiguous = fuzzy_score("main", "src/main.rs").unwrap();
        let scattered = fuzzy_score("main", "src/my_animation.rs").unwrap();
        assert!(contiguous > scattered);
        let file_name = fuzzy_score("lib", "crates/core/src/lib.rs").unwrap();
        let folder = fuzzy_score("lib", "lib/vendor/thing/other.rs").unwrap();
        assert!(file_name > folder);
    }
}
