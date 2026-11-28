//! The rail's Changes tab: git status for a thread's folder, per-file diffs,
//! staging, commit and push.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_git::{Change, DiffSide, FileChange, Repo, Status};

use crate::items::{self, icon};
use crate::theme::palette;

enum DiffState {
    Loading,
    Ready(String),
    Failed(String),
}

/// What to show for the repository right now.
enum Load {
    Loading,
    NotARepo,
    Loaded(Arc<Status>),
    Failed(String),
}

pub struct ChangesPanel {
    root: PathBuf,
    repo: Option<Repo>,
    load: Load,
    diffs: HashMap<(String, DiffSide), DiffState>,
    commit: Entity<TextareaState>,
    busy: bool,
    /// The result of the last action, and whether it failed.
    message: Option<(String, bool)>,
    refreshing: bool,
    /// Development aid: open every diff once status loads.
    #[cfg(feature = "dev-tools")]
    pub expand_on_load: bool,
    _tasks: Vec<Task<()>>,
}

impl ChangesPanel {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let commit = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder("Commit message")
        });
        let mut panel = Self {
            root,
            repo: None,
            load: Load::Loading,
            diffs: HashMap::new(),
            commit,
            busy: false,
            message: None,
            refreshing: false,
            #[cfg(feature = "dev-tools")]
            expand_on_load: std::env::var("HELM_DEV_EXPAND").is_ok_and(|value| value == "1"),
            _tasks: Vec::new(),
        };
        panel.refresh(cx);
        panel
    }

    /// Re-reads git status; ignored while a refresh is already running.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let root = self.root.clone();
        let repo = self.repo.clone();
        let task = cx.spawn(async move |this, cx| {
            let (repo, load) = cx
                .background_executor()
                .spawn(async move {
                    let Some(repo) = repo.or_else(|| Repo::discover(&root)) else {
                        return (None, Load::NotARepo);
                    };
                    let load = match repo.status() {
                        Ok(status) => Load::Loaded(Arc::new(status)),
                        Err(error) => Load::Failed(error.to_string()),
                    };
                    (Some(repo), load)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refreshing = false;
                this.repo = repo;
                this.load = load;
                // Diffs may be stale now; drop the ones for files that changed.
                if let Load::Loaded(status) = &this.load {
                    this.diffs
                        .retain(|(path, _), _| status.files.iter().any(|file| &file.path == path));
                }
                #[cfg(feature = "dev-tools")]
                if std::mem::take(&mut this.expand_on_load)
                    && let Load::Loaded(status) = &this.load
                {
                    let files: Vec<(String, DiffSide)> = status
                        .files
                        .iter()
                        .map(|file| {
                            let side = if file.untracked {
                                DiffSide::Untracked
                            } else if file.index.is_some() {
                                DiffSide::Staged
                            } else {
                                DiffSide::Unstaged
                            };
                            (file.path.clone(), side)
                        })
                        .collect();
                    for (path, side) in files {
                        this.toggle_diff(path, side, cx);
                    }
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn toggle_diff(&mut self, path: String, side: DiffSide, cx: &mut Context<Self>) {
        let key = (path.clone(), side);
        if self.diffs.remove(&key).is_some() {
            cx.notify();
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.diffs.insert(key.clone(), DiffState::Loading);
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { repo.file_diff(&path, side) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // The diff may have been collapsed while it loaded.
                if let Some(state) = this.diffs.get_mut(&key) {
                    *state = match result {
                        Ok(patch) => DiffState::Ready(patch),
                        Err(error) => DiffState::Failed(error.to_string()),
                    };
                    cx.notify();
                }
            });
        });
        self._tasks.push(task);
    }

    /// Runs a git action off the UI thread, then shows its result and refreshes.
    fn act(
        &mut self,
        action: impl FnOnce(&Repo) -> helm_git::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.busy = true;
        self.message = None;
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { action(&repo) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.message = match result {
                    Ok(message) if message.is_empty() => None,
                    Ok(message) => Some((message, false)),
                    Err(error) => Some((error.to_string(), true)),
                };
                this.diffs.clear();
                this.refresh(cx);
            });
        });
        self._tasks.push(task);
    }

    fn stage(&mut self, path: String, cx: &mut Context<Self>) {
        self.act(move |repo| repo.stage(&[path]).map(|()| String::new()), cx);
    }

    fn unstage(&mut self, path: String, cx: &mut Context<Self>) {
        self.act(
            move |repo| repo.unstage(&[path]).map(|()| String::new()),
            cx,
        );
    }

    fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.act(|repo| repo.stage_all().map(|()| String::new()), cx);
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.commit.read(cx).value().to_string();
        if message.trim().is_empty() {
            self.message = Some(("Write a commit message first.".into(), true));
            cx.notify();
            return;
        }
        self.commit
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.act(
            move |repo| {
                repo.commit(&message)
                    .map(|hash| format!("Committed {hash}."))
            },
            cx,
        );
    }

    fn push(&mut self, cx: &mut Context<Self>) {
        self.act(|repo| repo.push(), cx);
    }

    fn render_file(&self, file: &FileChange, side: DiffSide, cx: &mut Context<Self>) -> AnyElement {
        let (letter, color) = match (side, file) {
            (_, file) if file.conflicted => ('U', palette::danger()),
            (DiffSide::Untracked, _) => ('?', palette::success()),
            (DiffSide::Staged, file) => change_look(file.index),
            (DiffSide::Unstaged, file) => change_look(file.worktree),
        };
        let lines = match side {
            DiffSide::Staged => file.staged_lines,
            DiffSide::Unstaged => file.unstaged_lines,
            DiffSide::Untracked => None,
        };
        let (dir, name) = match file.path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), file.path.clone()),
        };
        let key = (file.path.clone(), side);
        let expanded = self.diffs.get(&key);
        let path = file.path.clone();
        let id = format!("{}-{:?}", file.path, side);

        let action = match side {
            DiffSide::Staged => Button::new(SharedString::from(format!("unstage-{id}")))
                .icon(Icon::new(IconName::Minus))
                .ghost()
                .xsmall()
                .tooltip("Unstage")
                .disabled(self.busy)
                .on_click(cx.listener({
                    let path = path.clone();
                    move |this, _: &ClickEvent, _, cx| this.unstage(path.clone(), cx)
                })),
            _ => Button::new(SharedString::from(format!("stage-{id}")))
                .icon(Icon::new(IconName::Plus))
                .ghost()
                .xsmall()
                .tooltip("Stage")
                .disabled(self.busy || file.conflicted)
                .on_click(cx.listener({
                    let path = path.clone();
                    move |this, _: &ClickEvent, _, cx| this.stage(path.clone(), cx)
                })),
        };

        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(SharedString::from(format!("file-{id}")))
                    .w_full()
                    .gap_2()
                    .px_1p5()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .hover(|style| style.bg(palette::hover()))
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let path = path.clone();
                        move |this, _: &ClickEvent, _, cx| this.toggle_diff(path.clone(), side, cx)
                    }))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_shrink_0()
                            .text_color(color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(letter.to_string()),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(palette::text())
                                    .child(name),
                            )
                            .child(
                                div()
                                    .ml_1p5()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(palette::subtle())
                                    .child(dir),
                            ),
                    )
                    .children(lines.map(|(added, removed)| {
                        h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_color(palette::success())
                                    .child(format!("+{added}")),
                            )
                            .child(
                                div()
                                    .text_color(palette::danger())
                                    .child(format!("−{removed}")),
                            )
                    }))
                    .child(action),
            )
            .children(expanded.map(|state| {
                match state {
                    DiffState::Loading => h_flex()
                        .px_2()
                        .py_1()
                        .child(Spinner::new().xsmall())
                        .into_any_element(),
                    DiffState::Failed(error) => div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(palette::danger())
                        .child(error.clone())
                        .into_any_element(),
                    DiffState::Ready(patch) => div()
                        .pl_4()
                        .py_1()
                        .child(items::patch_block(patch, cx))
                        .into_any_element(),
                }
            }))
            .into_any_element()
    }

    fn section(
        &self,
        title: &str,
        files: Vec<&FileChange>,
        side: DiffSide,
        action: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if files.is_empty() {
            return None;
        }
        let count = files.len();
        let rows: Vec<AnyElement> = files
            .into_iter()
            .map(|file| self.render_file(file, side, cx))
            .collect();
        Some(
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .h(px(26.))
                        .gap_2()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(div().flex_1().child(format!("{title} · {count}")))
                        .children(action),
                )
                .children(rows)
                .into_any_element(),
        )
    }
}

fn change_look(change: Option<Change>) -> (char, Hsla) {
    match change {
        Some(Change::Added) => ('A', palette::success()),
        Some(Change::Deleted) => ('D', palette::danger()),
        Some(Change::Renamed) => ('R', palette::running()),
        Some(change) => (change.letter(), palette::attention()),
        None => (' ', palette::subtle()),
    }
}

impl ChangesPanel {
    fn render_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = match &self.load {
            Load::Loaded(status) => Some(status.clone()),
            _ => None,
        };
        let header = h_flex()
            .gap_2()
            .text_sm()
            .child(icon(IconName::GitBranch).text_color(palette::muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette::text())
                    .child(match &status {
                        Some(status) => status
                            .branch
                            .clone()
                            .unwrap_or_else(|| "Detached HEAD".into()),
                        None => "Changes".into(),
                    }),
            )
            .children(status.as_ref().and_then(|status| {
                let mut sync = Vec::new();
                if status.ahead > 0 {
                    sync.push(format!("↑{}", status.ahead));
                }
                if status.behind > 0 {
                    sync.push(format!("↓{}", status.behind));
                }
                (!sync.is_empty()).then(|| {
                    div()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(sync.join(" "))
                })
            }))
            .child(
                Button::new("refresh-changes")
                    .icon(Icon::new(IconName::RefreshCw))
                    .ghost()
                    .small()
                    .tooltip("Refresh")
                    .loading(self.refreshing || self.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
            );

        let mut body: Vec<AnyElement> = Vec::new();
        match (&self.load, &status) {
            (Load::Loading, _) => body.push(muted("Reading git status…")),
            (Load::NotARepo, _) => body.push(muted("This folder isn't a git repository.")),
            (Load::Failed(error), _) => body.push(
                div()
                    .text_xs()
                    .text_color(palette::danger())
                    .child(error.clone())
                    .into_any_element(),
            ),
            (Load::Loaded(_), Some(status)) => {
                if status.is_clean() {
                    body.push(muted("No changes."));
                }
                let conflicted: Vec<_> = status.conflicted().collect();
                let staged: Vec<_> = status.staged().collect();
                let unstaged: Vec<_> = status.unstaged().collect();
                let untracked: Vec<_> = status.untracked().collect();
                let can_stage_all = !unstaged.is_empty() || !untracked.is_empty();
                let stage_all = can_stage_all.then(|| {
                    Button::new("stage-all")
                        .label("Stage all")
                        .ghost()
                        .xsmall()
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stage_all(cx)))
                        .into_any_element()
                });
                body.extend(self.section("Conflicts", conflicted, DiffSide::Unstaged, None, cx));
                body.extend(self.section("Staged", staged, DiffSide::Staged, None, cx));
                body.extend(self.section("Changes", unstaged, DiffSide::Unstaged, stage_all, cx));
                body.extend(self.section("Untracked", untracked, DiffSide::Untracked, None, cx));
            }
            (Load::Loaded(_), None) => {}
        }

        let staged_count = status.as_ref().map_or(0, |status| status.staged().count());
        let can_push = status.as_ref().is_some_and(|status| {
            status.branch.is_some() && (status.ahead > 0 || status.upstream.is_none())
        });

        v_flex()
            .w_full()
            .gap_3()
            .child(header)
            .children(self.message.as_ref().map(|(message, failed)| {
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .text_xs()
                    .bg(if *failed {
                        palette::danger().opacity(0.1)
                    } else {
                        palette::success().opacity(0.1)
                    })
                    .text_color(if *failed {
                        palette::danger()
                    } else {
                        palette::success()
                    })
                    .child(message.clone())
            }))
            .children(body)
            .when(staged_count > 0 || can_push, |panel| {
                panel.child(
                    v_flex()
                        .gap_2()
                        .pt_1()
                        .when(staged_count > 0, |box_| {
                            box_.child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(palette::hairline())
                                    .bg(palette::panel_raised())
                                    .text_sm()
                                    .child(Textarea::new(&self.commit).appearance(false)),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .when(staged_count > 0, |row| {
                                    row.child(
                                        Button::new("commit")
                                            .label(format!("Commit {staged_count}"))
                                            .primary()
                                            .small()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.commit(window, cx)
                                                },
                                            )),
                                    )
                                })
                                .when(can_push, |row| {
                                    row.child(
                                        Button::new("push")
                                            .label("Push")
                                            .icon(Icon::new(IconName::ArrowUp))
                                            .outline()
                                            .small()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _, cx| this.push(cx),
                                            )),
                                    )
                                }),
                        ),
                )
            })
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The panel scrolls itself, so the rail can reuse it while the rest of
        // the window redraws.
        items::rail_scroll("changes-scroll", self.render_panel(window, cx))
    }
}

fn muted(text: &str) -> AnyElement {
    div()
        .text_xs()
        .text_color(palette::subtle())
        .child(text.to_string())
        .into_any_element()
}
