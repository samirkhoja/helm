//! The main window: sidebar of projects and threads, the active thread, and
//! the rail with everything that needs you.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, TitleBar, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::swarm::{DEFAULT_HANDLES, Swarm, SwarmAgent, SwarmKind, SwarmRole, SwarmState};
use helm_core::{ConfigKind, PermissionKind, PermissionRequest, ProjectId, SwarmId, ThreadId};
use helm_store::{ProjectRecord, Store, now_ms};

use crate::actions::{
    CloseThread, Dismiss, FocusComposer, NewSwarm, NewThread, NextThread, OpenPalette, OpenProject,
    OpenSettings, PreviousThread, StopTurn, ToggleRail, ToggleSidebar,
};
use crate::app_state::AppState;
use crate::changes::ChangesPanel;
use crate::command_palette::{Palette, PaletteAction, PaletteEvent, PaletteTarget, PaletteThread};
use crate::files::{FilePreview, FilesEvent, FilesPanel, PreviewEvent};
use crate::harness_settings::{HarnessSettings, SettingsEvent};
use crate::items::{self, icon};
use crate::swarm_view::{
    SwarmPanel, SwarmPanelEvent, SwarmPlan, SwarmSheet, SwarmSheetEvent, SwarmTab, agent_look,
    progress_bar, swarm_agent_look,
};
use crate::swarms::{self, Membership, Swarms, SwarmsGlobal};
use crate::theme::palette;
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};
use crate::thread_view::ThreadView;

/// How often relative times ("2m") and waiting ages refresh.
const CLOCK_TICK: Duration = Duration::from_secs(30);

struct Project {
    id: ProjectId,
    name: SharedString,
    root: PathBuf,
    threads: Vec<Entity<ThreadModel>>,
    collapsed: bool,
    created_at: i64,
}

impl Project {
    fn record(&self) -> ProjectRecord {
        ProjectRecord {
            id: self.id,
            name: self.name.to_string(),
            root: self.root.clone(),
            collapsed: self.collapsed,
            created_at: self.created_at,
            last_opened_at: now_ms(),
        }
    }
}

/// A swarm as the sidebar shows it.
struct SidebarSwarm {
    id: SwarmId,
    title: SharedString,
    state: SwarmState,
    counts: helm_core::swarm::BoardCounts,
    needs_you: usize,
    agents: Vec<ThreadId>,
}

/// A permission request waiting for the human, in any thread.
struct PendingAsk {
    thread: Entity<ThreadModel>,
    thread_id: ThreadId,
    thread_title: SharedString,
    harness: String,
    request: PermissionRequest,
    since: Instant,
}

pub struct Workspace {
    projects: Vec<Project>,
    views: HashMap<ThreadId, Entity<ThreadView>>,
    active: Option<ThreadId>,
    sidebar_open: bool,
    rail_open: bool,
    rail_tab: RailTab,
    /// Per-folder Changes and Files panels, made when first shown.
    changes: HashMap<PathBuf, Entity<ChangesPanel>>,
    files: HashMap<PathBuf, Entity<FilesPanel>>,
    /// A file shown in place of the thread.
    preview: Option<Entity<FilePreview>>,
    /// The command palette, while open.
    palette: Option<Entity<Palette>>,
    /// The Agents settings page, shown in place of the thread while open.
    settings: Option<Entity<HarnessSettings>>,
    /// The swarm coordinator.
    swarms: Entity<Swarms>,
    /// The New swarm sheet, while open.
    swarm_sheet: Option<Entity<SwarmSheet>>,
    swarm_panels: HashMap<SwarmId, Entity<SwarmPanel>>,
    collapsed_swarms: HashSet<SwarmId>,
    focus_handle: FocusHandle,
    _clock: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK_TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let swarms = cx.new(Swarms::new);
        cx.set_global(SwarmsGlobal(swarms.clone()));
        let watch_swarms = cx.observe(&swarms, |_, _, cx| cx.notify());
        let archived = cx.subscribe_in(
            &swarms,
            window,
            |this, _, event: &swarms::SwarmArchived, window, cx| {
                this.swarm_archived(event.swarm, &event.threads, window, cx)
            },
        );
        let workers = cx.subscribe_in(
            &swarms,
            window,
            |this, _, event: &swarms::WorkerWanted, window, cx| {
                this.spawn_worker_thread(event.swarm, event.handle.clone(), window, cx)
            },
        );
        let mut workspace = Self {
            projects: Vec::new(),
            views: HashMap::new(),
            active: None,
            sidebar_open: true,
            rail_open: false,
            rail_tab: RailTab::Changes,
            changes: HashMap::new(),
            files: HashMap::new(),
            preview: None,
            palette: None,
            settings: None,
            swarms,
            swarm_sheet: None,
            swarm_panels: HashMap::new(),
            collapsed_swarms: HashSet::new(),
            focus_handle: cx.focus_handle(),
            _clock: clock,
            _subscriptions: vec![watch_swarms, workers, archived],
        };
        workspace.restore(cx);

        // Open the project Helm was started in, at its latest thread; else the
        // latest thread anywhere.
        let initial = initial_project().map(|root| workspace.add_project(root, cx));
        let latest = match initial {
            Some(project) => workspace
                .projects
                .iter()
                .find(|p| p.id == project)
                .and_then(|p| p.threads.first().cloned()),
            None => workspace
                .projects
                .iter()
                .flat_map(|p| p.threads.iter())
                .max_by_key(|thread| thread.read(cx).last_activity)
                .cloned(),
        };
        match (latest, initial) {
            (Some(thread), _) => {
                let id = thread.read(cx).id;
                workspace.activate(id, window, cx);
            }
            (None, Some(project)) => workspace.new_thread_in(project, window, cx),
            (None, None) => {}
        }
        workspace
    }

    /// Rebuilds projects and threads saved in earlier runs.
    fn restore(&mut self, cx: &mut Context<Self>) {
        let Some(store) = AppState::global(cx).store().cloned() else {
            return;
        };
        import_legacy_projects(&store);
        let (projects, threads) = match (store.load_projects(), store.load_threads()) {
            (Ok(projects), Ok(threads)) => (projects, threads),
            (Err(error), _) | (_, Err(error)) => {
                tracing::error!("{error:#}; starting without saved threads");
                return;
            }
        };
        for record in projects {
            self.projects.push(Project {
                id: record.id,
                name: record.name.into(),
                root: record.root,
                threads: Vec::new(),
                collapsed: record.collapsed,
                created_at: record.created_at,
            });
        }
        for record in threads {
            let Some(project) = self.projects.iter_mut().find(|p| p.id == record.project_id) else {
                continue;
            };
            let harness = AppState::global(cx).harness_or_unknown(&record.harness_id);
            let name = project.name.clone();
            let thread = cx.new(|_| ThreadModel::restored(record, name, harness));
            project.threads.push(thread);
        }
        match store.load_swarms() {
            Ok(saved) => self
                .swarms
                .update(cx, |swarms, cx| swarms.restore(saved, cx)),
            Err(error) => tracing::error!("{error:#}; starting without saved swarms"),
        }
        let threads: Vec<_> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.clone())
            .collect();
        for thread in threads {
            let membership = self
                .swarms
                .update(cx, |swarms, cx| swarms.attach_thread(&thread, cx));
            if membership.is_some() {
                thread.update(cx, |thread, _| thread.membership = membership);
            }
            self.track(&thread, cx);
        }
    }

    fn add_project(&mut self, root: PathBuf, cx: &App) -> ProjectId {
        if let Some(project) = self.projects.iter().find(|project| project.root == root) {
            return project.id;
        }
        let project = Project {
            id: ProjectId::new(),
            name: project_name(&root).into(),
            root,
            threads: Vec::new(),
            collapsed: false,
            created_at: now_ms(),
        };
        let id = project.id;
        self.save_project(&project, cx);
        self.projects.push(project);
        id
    }

    fn save_project(&self, project: &Project, cx: &App) {
        if let Some(store) = AppState::global(cx).store() {
            store.save_project(project.record());
        }
    }

    fn track(&mut self, thread: &Entity<ThreadModel>, cx: &mut Context<Self>) {
        self._subscriptions.push(cx.subscribe(
            thread,
            |this, thread, event: &ThreadModelEvent, cx| {
                // Work finished in the thread you're looking at is already read.
                if this.active == Some(thread.read(cx).id) && thread.read(cx).unread {
                    thread.update(cx, |thread, cx| thread.mark_read(cx));
                }
                // The agent may have changed files; update its folder's Changes.
                if matches!(event, ThreadModelEvent::Status)
                    && thread.read(cx).status == ThreadStatus::Idle
                    && let Some(panel) = this.changes.get(&thread.read(cx).root)
                {
                    panel.update(cx, |panel, cx| panel.refresh(cx));
                }
                cx.notify();
            },
        ));
    }

    fn thread(&self, id: ThreadId, cx: &App) -> Option<Entity<ThreadModel>> {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .find(|thread| thread.read(cx).id == id)
            .cloned()
    }

    fn active_project(&self, cx: &App) -> Option<ProjectId> {
        let active = self.active?;
        self.projects
            .iter()
            .find(|project| {
                project
                    .threads
                    .iter()
                    .any(|thread| thread.read(cx).id == active)
            })
            .map(|project| project.id)
    }

    fn active_thread(&self, cx: &App) -> Option<Entity<ThreadModel>> {
        let view = self.active.and_then(|id| self.views.get(&id))?;
        Some(view.read(cx).thread().clone())
    }

    fn new_thread_in(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) else {
            return;
        };
        if project.collapsed {
            project.collapsed = false;
            let record = project.record();
            if let Some(store) = AppState::global(cx).store() {
                store.save_project(record);
            }
        }
        let harness = AppState::global(cx).default_harness();
        let (name, root) = (project.name.clone(), project.root.clone());
        let thread = cx.new(|_| ThreadModel::new(project_id, name, root, harness));
        let id = thread.read(cx).id;
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) {
            project.threads.insert(0, thread.clone());
        }
        self.track(&thread, cx);
        self.activate(id, window, cx);
    }

    fn toggle_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        let settings = cx.new(|cx| HarnessSettings::new(window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &settings,
            window,
            |this, _, event: &SettingsEvent, window, cx| match event {
                SettingsEvent::Close => this.close_settings(window, cx),
            },
        ));
        self.settings = Some(settings);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            if let Some(view) = self.active.and_then(|id| self.views.get(&id)) {
                view.update(cx, |view, cx| view.focus_composer(window, cx));
            }
            cx.notify();
        }
    }

    fn new_swarm(&mut self, _: &NewSwarm, window: &mut Window, cx: &mut Context<Self>) {
        let project = self
            .active_project(cx)
            .or_else(|| self.projects.first().map(|project| project.id));
        match project {
            Some(project) => self.open_swarm_sheet(project, window, cx),
            None => self.open_project(&OpenProject, window, cx),
        }
    }

    fn open_swarm_sheet(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.projects.iter().find(|p| p.id == project) else {
            return;
        };
        let (name, root) = (found.name.clone(), found.root.clone());
        let can_branch = helm_git::Repo::discover(&root).is_some_and(|repo| repo.has_commits());
        let sheet = cx.new(|cx| SwarmSheet::new(project, name, can_branch, window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &SwarmSheetEvent, window, cx| match event {
                SwarmSheetEvent::Cancel => this.close_swarm_sheet(window, cx),
                SwarmSheetEvent::Start(plan) => {
                    let plan = SwarmPlan {
                        project: plan.project,
                        kind: plan.kind,
                        goal: plan.goal.clone(),
                        harnesses: plan.harnesses.clone(),
                        worktrees: plan.worktrees,
                        max_workers: plan.max_workers,
                        merge_policy: plan.merge_policy,
                    };
                    this.close_swarm_sheet(window, cx);
                    this.start_swarm(plan, window, cx);
                }
            },
        ));
        self.swarm_sheet = Some(sheet);
        cx.notify();
    }

    fn close_swarm_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.swarm_sheet.take().is_some() {
            if let Some(view) = self.active.and_then(|id| self.views.get(&id)) {
                view.update(cx, |view, cx| view.focus_composer(window, cx));
            }
            cx.notify();
        }
    }

    /// Creates a swarm's worktrees (off the UI thread), then its agents'
    /// threads, and starts its first agent: the lead, or the first peer.
    fn start_swarm(&mut self, plan: SwarmPlan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|p| p.id == plan.project) else {
            return;
        };
        let (project_name, root) = (project.name.clone(), project.root.clone());
        let mut swarm = Swarm::new(
            plan.project,
            plan.kind,
            Swarm::title_from_goal(&plan.goal),
            plan.goal.clone(),
            now_ms(),
        );
        swarm.settings.worktrees = plan.worktrees;
        swarm.settings.max_workers = plan.max_workers;
        swarm.settings.merge_policy = plan.merge_policy;
        let slug = swarms::slug(&swarm.title, swarm.id);
        let folder = plan
            .worktrees
            .then(|| swarms::worktree_folder(&project_name, &slug))
            .flatten();
        let led = plan.kind == SwarmKind::Orchestrated;
        let count = if led { 1 } else { plan.harnesses.len() };
        let handles: Vec<String> = DEFAULT_HANDLES
            .iter()
            .take(count)
            .map(|handle| handle.to_string())
            .collect();
        // A lead works on the integration branch that workers merge into.
        let branches: Vec<String> = handles
            .iter()
            .map(|handle| {
                if led {
                    format!("helm/{slug}/integration")
                } else {
                    format!("helm/{slug}/{handle}")
                }
            })
            .collect();
        // Peers' branches are combined into an integration branch at the
        // end, as a lead's workers are along the way.
        let combine_into = (!led).then(|| format!("helm/{slug}/integration"));
        let task = cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_executor()
                .spawn({
                    let (root, handles) = (root.clone(), handles.clone());
                    async move {
                        let (Some(folder), Some(repo)) = (folder, helm_git::Repo::discover(&root))
                        else {
                            return (Vec::new(), None, None);
                        };
                        let base = repo.status().ok().and_then(|status| status.branch);
                        let mut made = Vec::new();
                        for (handle, branch) in handles.iter().zip(&branches) {
                            let path = folder.join(handle);
                            if let Err(error) = repo.add_worktree(&path, branch, None) {
                                return (made, Some(error.to_string()), base);
                            }
                            made.push((path, branch.clone()));
                        }
                        if let Some(branch) = combine_into {
                            let path = folder.join("integration");
                            if let Err(error) = repo.add_worktree(&path, &branch, None) {
                                return (made, Some(error.to_string()), base);
                            }
                            made.push((path, branch));
                        }
                        (made, None, base)
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_swarm(swarm, plan, handles, made, window, cx)
            });
        });
        task.detach();
    }

    fn finish_swarm(
        &mut self,
        mut swarm: Swarm,
        plan: SwarmPlan,
        handles: Vec<String>,
        worktrees: (Vec<(PathBuf, String)>, Option<String>, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (made, error, base) = worktrees;
        // All agents get a worktree, or none do.
        let made = if error.is_some() { Vec::new() } else { made };
        let Some(project) = self.projects.iter().find(|p| p.id == plan.project) else {
            return;
        };
        let (name, root) = (project.name.clone(), project.root.clone());
        let role = if plan.kind == SwarmKind::Orchestrated {
            SwarmRole::Lead
        } else {
            SwarmRole::Peer
        };
        // A lead works in the integration worktree; peers' is the one after
        // their own.
        let integration = match role {
            SwarmRole::Lead => made.first(),
            _ => made.get(handles.len()),
        };
        if let Some((path, branch)) = integration {
            swarm.integration = Some(helm_core::swarm::Integration {
                worktree: path.clone(),
                branch: branch.clone(),
                base,
            });
        }
        let mut threads = Vec::new();
        for (index, (handle, harness)) in handles.iter().zip(&plan.harnesses).enumerate() {
            let worktree = made.get(index).cloned();
            let folder = worktree
                .as_ref()
                .map(|(path, _)| path.clone())
                .unwrap_or_else(|| root.clone());
            let thread =
                cx.new(|_| ThreadModel::new(plan.project, name.clone(), folder, harness.clone()));
            let id = thread.read(cx).id;
            let _ = swarm.add_agent(SwarmAgent {
                handle: handle.clone(),
                role,
                thread: id,
                harness: harness.id.clone(),
                summary: None,
                worktree: worktree.as_ref().map(|(path, _)| path.clone()),
                branch: worktree.map(|(_, branch)| branch),
                phase: Default::default(),
                brief: None,
            });
            thread.update(cx, |thread, _| {
                thread.title = Some(format!("@{handle}").into());
                thread.membership = Some(Membership {
                    swarm: swarm.id,
                    handle: handle.clone(),
                    role,
                });
            });
            threads.push(thread);
        }
        if let Some(error) = &error {
            tracing::warn!(%error, "swarm worktrees failed; agents share the project folder");
        }
        let id = swarm.id;
        // The swarm's row first: threads refer to it.
        self.swarms
            .update(cx, |swarms, cx| swarms.create(swarm, &threads, cx));
        for thread in &threads {
            thread.update(cx, |thread, cx| thread.persist(cx));
        }
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == plan.project) {
            for thread in threads.iter().rev() {
                project.threads.insert(0, thread.clone());
            }
            project.collapsed = false;
        }
        for thread in &threads {
            self.track(thread, cx);
        }
        if let (Some(error), Some(first)) = (error, threads.first()) {
            first.update(cx, |thread, cx| {
                thread.notice(
                    format!(
                        "Helm couldn't make worktrees ({error}), so the agents share the \
                         project folder."
                    ),
                    cx,
                )
            });
        }
        self.swarms.update(cx, |swarms, cx| swarms.kickoff(id, cx));
        self.rail_open = true;
        self.rail_tab = RailTab::Agents;
        if let Some(first) = threads.first() {
            let first = first.read(cx).id;
            self.activate(first, window, cx);
        }
        cx.notify();
    }

    /// A lead started a worker: make its worktree (from the lead's branch)
    /// and thread, then hand it to the coordinator to brief.
    fn spawn_worker_thread(
        &mut self,
        swarm: SwarmId,
        handle: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (agent, integration, project_id) = {
            let swarms = self.swarms.read(cx);
            let Some(found) = swarms.get(swarm) else {
                return;
            };
            let Some(agent) = found.agent(&handle).cloned() else {
                return;
            };
            (agent, found.integration.clone(), found.project)
        };
        let Some(project) = self.projects.iter().find(|p| p.id == project_id) else {
            return;
        };
        let (name, root) = (project.name.clone(), project.root.clone());
        let harness = AppState::global(cx).harness_or_unknown(&agent.harness);
        let task = cx.spawn_in(window, async move |this, cx| {
            let worktree = cx
                .background_executor()
                .spawn({
                    let handle = handle.clone();
                    async move {
                        let integration = integration?;
                        let repo = helm_git::Repo::discover(&integration.worktree)?;
                        let path = integration.worktree.parent()?.join(&handle);
                        let branch = match integration.branch.rsplit_once('/') {
                            Some((prefix, _)) => format!("{prefix}/{handle}"),
                            None => format!("{}-{handle}", integration.branch),
                        };
                        // A start cut off by a quit may have made it already.
                        let existing = helm_git::Repo::discover(&path)
                            .and_then(|worktree| worktree.status().ok())
                            .and_then(|status| status.branch);
                        if existing.as_deref() == Some(branch.as_str()) {
                            return Some(Ok((path, branch)));
                        }
                        Some(
                            repo.add_worktree(&path, &branch, Some(&integration.branch))
                                .map(|()| (path, branch))
                                .map_err(|error| error.to_string()),
                        )
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let (worktree, error) = match worktree {
                    Some(Ok(made)) => (Some(made), None),
                    Some(Err(error)) => (None, Some(error)),
                    None => (None, None),
                };
                let folder = worktree
                    .as_ref()
                    .map(|(path, _)| path.clone())
                    .unwrap_or_else(|| root.clone());
                let thread = cx.new(|_| {
                    let mut thread = ThreadModel::new(project_id, name.clone(), folder, harness.clone());
                    thread.id = agent.thread;
                    thread.title = Some(format!("@{}", agent.handle).into());
                    thread.membership = Some(Membership {
                        swarm,
                        handle: agent.handle.clone(),
                        role: agent.role,
                    });
                    thread
                });
                if let Some(error) = error {
                    thread.update(cx, |thread, cx| {
                        thread.notice(
                            format!("Helm couldn't make this worker's worktree ({error}), so it works in the project folder."),
                            cx,
                        )
                    });
                }
                if let Some(project) = this.projects.iter_mut().find(|p| p.id == project_id) {
                    project.threads.insert(0, thread.clone());
                }
                this.track(&thread, cx);
                this.swarms.update(cx, |swarms, cx| {
                    swarms.worker_ready(swarm, &agent.handle, &thread, worktree, cx)
                });
                let _ = window;
                cx.notify();
            });
        });
        task.detach();
    }

    /// Drops an archived swarm's threads from the sidebar and views.
    fn swarm_archived(
        &mut self,
        swarm: SwarmId,
        threads: &[ThreadId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for project in &mut self.projects {
            project
                .threads
                .retain(|thread| !threads.contains(&thread.read(cx).id));
        }
        for thread in threads {
            self.views.remove(thread);
        }
        self.swarm_panels.remove(&swarm);
        self.collapsed_swarms.remove(&swarm);
        if self.active.is_some_and(|active| threads.contains(&active)) {
            self.active = None;
            if let Some(next) = self.ordered_threads(cx).first().copied() {
                self.activate(next, window, cx);
            }
        }
        cx.notify();
    }

    /// The swarm the active thread belongs to.
    fn active_swarm(&self, cx: &App) -> Option<SwarmId> {
        self.active_thread(cx)?
            .read(cx)
            .membership
            .as_ref()
            .map(|membership| membership.swarm)
    }

    fn activate(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(id, cx) else {
            return;
        };
        self.active = Some(id);
        self.preview = None;
        // Views are made on first open; restored transcripts load then too.
        let view = self
            .views
            .entry(id)
            .or_insert_with(|| cx.new(|cx| ThreadView::new(thread.clone(), window, cx)))
            .clone();
        thread.update(cx, |thread, cx| {
            thread.ensure_loaded(cx);
            thread.mark_read(cx);
        });
        view.update(cx, |view, cx| view.focus_composer(window, cx));
        cx.notify();
    }

    /// Threads in sidebar order.
    fn ordered_threads(&self, cx: &App) -> Vec<ThreadId> {
        self.projects
            .iter()
            .filter(|project| !project.collapsed)
            .flat_map(|project| project.threads.iter().map(|thread| thread.read(cx).id))
            .collect()
    }

    /// Every permission request waiting for the human, oldest first.
    fn pending_asks(&self, cx: &App) -> Vec<PendingAsk> {
        let mut asks: Vec<PendingAsk> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .flat_map(|thread| {
                let model = thread.read(cx);
                model
                    .pending_requests()
                    .into_iter()
                    .map(|(request, since)| PendingAsk {
                        thread: thread.clone(),
                        thread_id: model.id,
                        thread_title: model.display_title(),
                        harness: model.harness.name.clone(),
                        request,
                        since,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        asks.sort_by_key(|ask| ask.since);
        asks
    }

    fn open_project(&mut self, _: &OpenProject, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(root) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let project = this.add_project(root, cx);
                this.new_thread_in(project, window, cx);
            });
        })
        .detach();
    }

    fn new_thread(&mut self, _: &NewThread, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .active_project(cx)
            .or_else(|| self.projects.first().map(|project| project.id))
        {
            Some(project) => self.new_thread_in(project, window, cx),
            None => self.open_project(&OpenProject, window, cx),
        }
    }

    fn close_thread(&mut self, _: &CloseThread, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.active else {
            return;
        };
        let order = self.ordered_threads(cx);
        let position = order.iter().position(|id| *id == active);
        // A swarm agent belongs to its swarm: closing only leaves its view.
        // Archiving it would leave the swarm delivering to a hidden thread.
        if self
            .thread(active, cx)
            .is_some_and(|thread| thread.read(cx).membership.is_some())
        {
            let next = position
                .map(|position| if position == 0 { 1 } else { position - 1 })
                .and_then(|index| order.get(index))
                .copied()
                .filter(|id| *id != active);
            self.views.remove(&active);
            self.active = None;
            if let Some(next) = next {
                self.activate(next, window, cx);
            }
            cx.notify();
            return;
        }
        for project in &mut self.projects {
            // Closing archives the thread: it leaves the sidebar, its history stays.
            project.threads.retain(|thread| {
                let keep = thread.read(cx).id != active;
                if !keep {
                    thread.update(cx, |thread, cx| thread.archive(cx));
                }
                keep
            });
        }
        self.views.remove(&active);
        self.active = None;
        let remaining = self.ordered_threads(cx);
        if let Some(next) = position
            .and_then(|position| remaining.get(position.min(remaining.len().saturating_sub(1))))
            .copied()
        {
            self.activate(next, window, cx);
        }
        cx.notify();
    }

    fn cycle(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.ordered_threads(cx);
        if order.is_empty() {
            return;
        }
        let current = self
            .active
            .and_then(|active| order.iter().position(|id| *id == active))
            .unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(order.len() as isize) as usize;
        self.activate(order[next], window, cx);
    }

    /// Opens the rail on a tab and optionally previews a file (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_show(&mut self, tab: Option<String>, file: Option<String>, cx: &mut Context<Self>) {
        if let Some(tab) = tab {
            self.rail_open = true;
            self.rail_tab = match tab.as_str() {
                "files" => RailTab::Files,
                "thread" => RailTab::Thread,
                "agents" => RailTab::Agents,
                "tasks" => RailTab::Tasks,
                _ => RailTab::Changes,
            };
        }
        if let Some(file) = file
            && let Some(thread) = self.active_thread(cx)
        {
            let root = thread.read(cx).root.clone();
            let (path, line) = match file.rsplit_once(':') {
                Some((path, line)) if line.parse::<u32>().is_ok() => {
                    (path.to_string(), line.parse().ok())
                }
                _ => (file, None),
            };
            self.open_preview(root, path, line, cx);
        }
        cx.notify();
    }

    /// Sends each prompt in its own thread in the active project (development
    /// builds only). The first prompt uses the active thread.
    #[cfg(feature = "dev-tools")]
    pub fn dev_send_prompts(
        &mut self,
        prompts: Vec<String>,
        auto_allow: bool,
        open_rail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rail_open |= open_rail;
        for (index, prompt) in prompts.into_iter().enumerate() {
            if index > 0
                && let Some(project) = self.active_project(cx)
            {
                self.new_thread_in(project, window, cx);
            }
            let Some(thread) = self.active_thread(cx) else {
                return;
            };
            if auto_allow {
                self._subscriptions.push(cx.subscribe(
                    &thread,
                    |_, thread, _: &ThreadModelEvent, cx| {
                        let pending: Vec<(u64, String)> = thread
                            .read(cx)
                            .pending_requests()
                            .into_iter()
                            .filter_map(|(request, _)| {
                                request
                                    .options
                                    .iter()
                                    .find(|option| option.kind.is_allow())
                                    .map(|option| (request.request_id, option.id.clone()))
                            })
                            .collect();
                        for (request_id, option_id) in pending {
                            thread.update(cx, |thread, cx| {
                                thread.respond_permission(request_id, Some(option_id), cx)
                            });
                        }
                    },
                ));
            }
            thread.update(cx, |thread, cx| thread.send_prompt(prompt, cx));
        }
        cx.notify();
    }

    fn render_title_bar(&self, waiting: usize, cx: &mut Context<Self>) -> AnyElement {
        let breadcrumb = self.active_thread(cx).map(|thread| {
            let thread = thread.read(cx);
            let swarm_title = thread.membership.as_ref().and_then(|membership| {
                self.swarms
                    .read(cx)
                    .get(membership.swarm)
                    .map(|swarm| swarm.title.clone())
            });
            h_flex()
                .min_w_0()
                .gap_1p5()
                .ml_2()
                .text_sm()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(palette::muted())
                        .child(thread.project_name.clone()),
                )
                .child(div().text_color(palette::subtle()).child("/"))
                .when_some(swarm_title, |crumbs, title| {
                    crumbs
                        .child(
                            h_flex()
                                .flex_shrink(1.)
                                .min_w_0()
                                .gap_1()
                                .text_color(palette::muted())
                                .child(icon(IconName::UsersRound).text_color(palette::accent()))
                                .child(div().min_w_0().truncate().child(title)),
                        )
                        .child(div().text_color(palette::subtle()).child("/"))
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::text())
                        .child(thread.display_title()),
                )
        });

        TitleBar::new()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .pr_2()
                    .gap_1()
                    .child(
                        Button::new("toggle-sidebar")
                            .icon(Icon::new(IconName::PanelLeft))
                            .ghost()
                            .tooltip("Toggle sidebar (⌘B)")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.sidebar_open = !this.sidebar_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("new-thread")
                            .icon(Icon::new(IconName::SquarePen))
                            .ghost()
                            .tooltip("New thread (⌘N)")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.new_thread(&NewThread, window, cx)
                            })),
                    )
                    .children(breadcrumb)
                    .child(div().flex_1())
                    .when(waiting > 0, |bar| {
                        bar.child(
                            h_flex()
                                .id("waiting-on-you")
                                .flex_shrink_0()
                                .h(px(28.))
                                .px_3()
                                .mr_1()
                                .gap_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(palette::attention().opacity(0.35))
                                .bg(palette::attention().opacity(0.1))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::attention())
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.rail_open = true;
                                    cx.notify();
                                }))
                                .child(
                                    Icon::new(IconName::ShieldAlert)
                                        .small()
                                        .text_color(palette::attention()),
                                )
                                .child(format!("{waiting} waiting on you")),
                        )
                    })
                    .child(
                        Button::new("toggle-rail")
                            .icon(Icon::new(IconName::PanelRight))
                            .ghost()
                            .tooltip("Toggle rail (⌥⌘B)")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.rail_open = !this.rail_open;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    /// What the sidebar shows for each swarm in a project.
    fn sidebar_swarms(&self, project: ProjectId, cx: &App) -> Vec<SidebarSwarm> {
        let asks = self.pending_asks(cx);
        self.swarms
            .read(cx)
            .in_project(project)
            .into_iter()
            .map(|swarm| {
                let needs_you = asks
                    .iter()
                    .filter(|ask| swarm.agent_by_thread(ask.thread_id).is_some())
                    .count()
                    + swarm.needs_human();
                SidebarSwarm {
                    id: swarm.id,
                    title: swarm.title.clone().into(),
                    state: swarm.state,
                    counts: swarm.board.counts(),
                    needs_you,
                    agents: swarm.agents.iter().map(|agent| agent.thread).collect(),
                }
            })
            .collect()
    }

    fn render_swarm_row(
        &self,
        swarm: SidebarSwarm,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = swarm.id;
        let active = self.active_swarm(cx) == Some(id);
        let mut meta = format!(
            "{} of {} tasks done",
            swarm.counts.done,
            swarm.counts.total()
        );
        if swarm.counts.total() == 0 {
            meta = "Planning".into();
        }
        let (state_word, state_color) = match swarm.state {
            SwarmState::Paused => (Some("Paused"), palette::attention()),
            SwarmState::Finished => (Some("Finished"), palette::success()),
            SwarmState::Running => (None, palette::subtle()),
        };
        v_flex()
            .id(SharedString::from(format!("swarm-{id}")))
            .w_full()
            .px_2()
            .py_1p5()
            .gap_1()
            .rounded_md()
            .when(active, |row| row.bg(palette::hover()))
            .hover(|style| style.bg(palette::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.collapsed_swarms.remove(&id) {
                    this.collapsed_swarms.insert(id);
                }
                cx.notify();
            }))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .text_color(palette::subtle()),
                    )
                    .child(icon(IconName::UsersRound).text_color(palette::accent()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(swarm.title.clone()),
                    ),
            )
            .child(div().pl(px(44.)).child(progress_bar(&swarm.counts)))
            .child(
                h_flex()
                    .pl(px(44.))
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1()
                    .text_xs()
                    .text_color(palette::subtle())
                    .when_some(state_word, |row, word| {
                        row.child(div().text_color(state_color).child(word))
                            .child("·")
                    })
                    .child(meta)
                    .when(swarm.needs_you > 0, |row| {
                        row.child("·").child(
                            div()
                                .text_color(palette::attention())
                                .flex_shrink_0()
                                .child(if swarm.needs_you == 1 {
                                    "1 needs you".to_string()
                                } else {
                                    format!("{} need you", swarm.needs_you)
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_thread_row(
        &self,
        thread: &Entity<ThreadModel>,
        nested: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = thread.read(cx);
        let id = model.id;
        let active = self.active == Some(id);
        let unread = model.unread && !active;
        // Swarm agents always show their state; solo threads only notable ones.
        let look = if nested {
            let swarms = self.swarms.read(cx);
            match model.membership.as_ref().and_then(|membership| {
                swarms
                    .get(membership.swarm)
                    .map(|swarm| swarm_agent_look(swarm, &membership.handle, Some(model)))
            }) {
                Some(look) => Some(look),
                None => items::thread_status_look(&model.status, unread)
                    .or_else(|| Some(agent_look(model))),
            }
        } else {
            items::thread_status_look(&model.status, unread)
        };
        let when = items::relative_time(model.last_activity.elapsed());
        let detail = if nested {
            model
                .membership
                .as_ref()
                .and_then(|membership| {
                    self.swarms
                        .read(cx)
                        .get(membership.swarm)
                        .and_then(|swarm| swarm.agent_activity(&membership.handle))
                })
                .unwrap_or_else(|| model.harness.name.clone())
        } else {
            format!("{} · {when}", model.harness.name)
        };
        let meta = h_flex()
            .min_w_0()
            .gap_1()
            .text_xs()
            .text_color(palette::subtle())
            .when_some(look.as_ref(), |meta, look| {
                meta.child(
                    div()
                        .flex_shrink_0()
                        .text_color(look.color)
                        .child(look.word),
                )
                .child("·")
            })
            .child(div().min_w_0().truncate().child(detail));
        h_flex()
            .id(SharedString::from(format!("thread-{id}")))
            .w_full()
            .when(nested, |row| row.pl(px(30.)))
            .when(!nested, |row| row.pl_3())
            .pr_2()
            .py_1p5()
            .gap_2()
            .items_start()
            .rounded_md()
            .when(active, |el| el.bg(palette::selected()))
            .when(!active, |el| el.hover(|style| style.bg(palette::hover())))
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.activate(id, window, cx)),
            )
            .child(div().pt(px(3.)).child(items::status_icon(look.as_ref())))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(if active || unread || look.is_some() {
                                palette::text()
                            } else {
                                palette::muted()
                            })
                            .child(model.display_title()),
                    )
                    .child(meta),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for project in &self.projects {
            let project_id = project.id;
            let collapsed = project.collapsed;
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("project-{}", project.id)))
                    .group("project-row")
                    .w_full()
                    .h(px(34.))
                    .px_2()
                    .gap_1p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(palette::muted())
                    .hover(|style| style.bg(palette::hover()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(project) = this.projects.iter_mut().find(|p| p.id == project_id)
                        {
                            project.collapsed = !project.collapsed;
                        }
                        if let Some(project) = this.projects.iter().find(|p| p.id == project_id) {
                            this.save_project(project, cx);
                        }
                        cx.notify();
                    }))
                    .child(icon(if collapsed {
                        IconName::Folder
                    } else {
                        IconName::FolderOpen
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(project.name.clone()),
                    )
                    .child(
                        div()
                            .invisible()
                            .group_hover("project-row", |style| style.visible())
                            .child(
                                h_flex()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "swarm-in-{}",
                                            project.id
                                        )))
                                        .icon(Icon::new(IconName::UsersRound))
                                        .ghost()
                                        .small()
                                        .tooltip("New swarm in this project (⇧⌘N)")
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.open_swarm_sheet(project_id, window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "new-in-{}",
                                            project.id
                                        )))
                                        .icon(Icon::new(IconName::Plus))
                                        .ghost()
                                        .small()
                                        .tooltip("New thread in this project")
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.new_thread_in(project_id, window, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
            if collapsed {
                continue;
            }
            let project_swarms = self.sidebar_swarms(project_id, cx);
            for swarm in project_swarms {
                let collapsed = self.collapsed_swarms.contains(&swarm.id);
                let agents = swarm.agents.clone();
                rows.push(self.render_swarm_row(swarm, collapsed, cx));
                if collapsed {
                    continue;
                }
                for thread_id in agents {
                    if let Some(thread) = project
                        .threads
                        .iter()
                        .find(|thread| thread.read(cx).id == thread_id)
                    {
                        rows.push(self.render_thread_row(thread, true, cx));
                    }
                }
            }
            for thread in &project.threads {
                if thread.read(cx).membership.is_none() {
                    rows.push(self.render_thread_row(thread, false, cx));
                }
            }
        }

        v_flex()
            .h_full()
            .w(px(272.))
            .flex_shrink_0()
            .bg(palette::panel())
            .border_r_1()
            .border_color(palette::hairline())
            .child(
                h_flex()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(div().flex_1().child("Projects"))
                    .child(
                        Button::new("open-settings")
                            .icon(Icon::new(IconName::Settings))
                            .ghost()
                            .tooltip("Agents and harnesses (⌘,)")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.toggle_settings(&OpenSettings, window, cx)
                            })),
                    )
                    .child(
                        Button::new("open-project")
                            .icon(Icon::new(IconName::FolderPlus))
                            .ghost()
                            .tooltip("Open project (⌘O)")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_project(&OpenProject, window, cx)
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_3()
                    .gap_0p5()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_ask(&self, ask: PendingAsk, cx: &mut Context<Self>) -> AnyElement {
        let request_id = ask.request.request_id;
        let thread_id = ask.thread_id;
        let buttons: Vec<AnyElement> = ask
            .request
            .options
            .iter()
            .map(|option| {
                let thread = ask.thread.clone();
                let option_id = option.id.clone();
                let button = Button::new(SharedString::from(format!(
                    "ask-{thread_id}-{request_id}-{}",
                    option.id
                )))
                .label(option.name.clone())
                .small();
                let button = match option.kind {
                    PermissionKind::AllowOnce => button.primary(),
                    PermissionKind::AllowAlways => button.outline(),
                    _ => button.ghost(),
                };
                button
                    .on_click(move |_, _, cx| {
                        let option_id = option_id.clone();
                        thread.update(cx, |thread, cx| {
                            thread.respond_permission(request_id, Some(option_id), cx)
                        });
                    })
                    .into_any_element()
            })
            .collect();
        // "Open" sits on the card's first line, so the answer buttons get the row.
        let open = (self.active != Some(thread_id)).then(|| {
            Button::new(SharedString::from(format!(
                "ask-open-{thread_id}-{request_id}"
            )))
            .label("Open")
            .ghost()
            .xsmall()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activate(thread_id, window, cx)
            }))
        });

        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::attention().opacity(0.35))
            .bg(palette::attention().opacity(0.05))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(palette::muted())
                            .child(format!(
                                "{} · {} · {}",
                                ask.thread_title,
                                ask.harness,
                                items::relative_time(ask.since.elapsed())
                            )),
                    )
                    .children(open),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(palette::text())
                    .child(div().pt(px(2.)).child(
                        icon(items::tool_icon(ask.request.tool_kind)).text_color(palette::muted()),
                    ))
                    .child(div().flex_1().min_w_0().child(ask.request.title.clone())),
            )
            .child(h_flex().gap_1p5().flex_wrap().children(buttons))
            .into_any_element()
    }

    /// Threads whose agent is waiting for the human to sign in.
    fn pending_sign_ins(&self, cx: &App) -> Vec<Entity<ThreadModel>> {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .filter(|thread| !thread.read(cx).auth_methods().is_empty())
            .cloned()
            .collect()
    }

    fn waiting_count(&self, cx: &App) -> usize {
        let swarms = self.swarms.read(cx);
        self.pending_asks(cx).len()
            + self.pending_sign_ins(cx).len()
            + swarms.paused().len()
            + swarms.human_inbox().len()
            + swarms.merge_requests().len()
    }

    fn render_merge_request(
        &self,
        swarm: SwarmId,
        request: helm_core::swarm::MergeRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let swarms = self.swarms.read(cx);
        let Some(found) = swarms.get(swarm) else {
            return div().into_any_element();
        };
        let title = found
            .board
            .get(request.task)
            .map(|task| task.title.clone())
            .unwrap_or_default();
        let into = found
            .integration
            .as_ref()
            .map(|integration| integration.branch.clone())
            .unwrap_or_default();
        let lead = found
            .lead()
            .map(|lead| format!("@{}", lead.handle))
            .unwrap_or_else(|| "The lead".into());
        let worker_thread = swarms
            .thread(swarm, &request.handle)
            .map(|thread| thread.read(cx).id);
        let merging = swarms.is_merging(swarm, &request.handle);
        let notice = swarms.notices.get(&swarm).cloned();
        let handle = request.handle.clone();
        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::review().opacity(0.4))
            .bg(palette::review().opacity(0.06))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(format!("{lead} · {}", found.title)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(palette::text())
                    .child(
                        div()
                            .pt(px(2.))
                            .child(icon(IconName::GitMerge).text_color(palette::review())),
                    )
                    .child(div().flex_1().min_w_0().child(format!(
                        "Merge @{handle}'s T{} · {title} into {into}",
                        request.task
                    ))),
            )
            .when_some(notice, |card, notice| {
                card.child(div().text_xs().text_color(palette::muted()).child(notice))
            })
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(
                        Button::new(SharedString::from(format!("merge-{swarm}-{handle}")))
                            .label(if merging { "Merging…" } else { "Merge" })
                            .primary()
                            .small()
                            .disabled(merging)
                            .on_click(cx.listener({
                                let handle = handle.clone();
                                move |this, _: &ClickEvent, _, cx| {
                                    let handle = handle.clone();
                                    this.swarms.update(cx, |swarms, cx| {
                                        swarms.approve_merge(swarm, &handle, cx)
                                    })
                                }
                            })),
                    )
                    .when_some(worker_thread, |row, thread| {
                        row.child(
                            Button::new(SharedString::from(format!("merge-open-{swarm}-{handle}")))
                                .label(format!("Open @{handle}"))
                                .outline()
                                .small()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.rail_tab = RailTab::Changes;
                                    this.activate(thread, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!(
                            "merge-decline-{swarm}-{handle}"
                        )))
                        .label("Decline")
                        .ghost()
                        .small()
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                let handle = handle.clone();
                                this.swarms.update(cx, |swarms, cx| {
                                    swarms.decline_merge(swarm, &handle, cx)
                                })
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    fn render_paused_swarm(
        &self,
        swarm: SwarmId,
        title: String,
        reason: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::attention().opacity(0.35))
            .bg(palette::attention().opacity(0.05))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(format!("{title} · swarm paused")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(palette::text())
                    .child(
                        div()
                            .pt(px(2.))
                            .child(icon(IconName::Pause).text_color(palette::attention())),
                    )
                    .child(div().flex_1().min_w_0().child(reason)),
            )
            .child(
                h_flex().gap_1p5().child(
                    Button::new(SharedString::from(format!("resume-{swarm}")))
                        .label("Resume")
                        .icon(Icon::new(IconName::Play))
                        .primary()
                        .small()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.swarms
                                .update(cx, |swarms, cx| swarms.resume(swarm, cx))
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_human_message(
        &self,
        swarm: SwarmId,
        message: helm_core::swarm::SwarmMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let swarms = self.swarms.read(cx);
        let title = swarms
            .get(swarm)
            .map(|swarm| swarm.title.clone())
            .unwrap_or_default();
        let from_agent = swarms.thread(swarm, &message.from);
        let from = if message.from == helm_core::swarm::HELM {
            "Helm".to_string()
        } else {
            format!("@{}", message.from)
        };
        let seq = message.seq;
        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(format!("{from} → you · {title}")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(palette::text())
                    .child(
                        div()
                            .pt(px(2.))
                            .child(icon(IconName::MessagesSquare).text_color(palette::accent())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(6)
                            .child(message.body.clone()),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .when_some(from_agent, |row, thread| {
                        let thread_id = thread.read(cx).id;
                        row.child(
                            Button::new(SharedString::from(format!("reply-{swarm}-{seq}")))
                                .label("Reply")
                                .outline()
                                .small()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.swarms.update(cx, |swarms, cx| {
                                        swarms.dismiss_human_message(swarm, seq, cx)
                                    });
                                    this.activate(thread_id, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("dismiss-{swarm}-{seq}")))
                            .label("Dismiss")
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.swarms.update(cx, |swarms, cx| {
                                    swarms.dismiss_human_message(swarm, seq, cx)
                                })
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_sign_in_ask(
        &self,
        thread: Entity<ThreadModel>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = thread.read(cx);
        let thread_id = model.id;
        let title = model.display_title();
        let harness = model.harness.name.clone();
        let buttons: Vec<AnyElement> = model
            .auth_methods()
            .iter()
            .filter(|method| !method.in_terminal)
            .enumerate()
            .map(|(index, method)| {
                let thread = thread.clone();
                let method_id = method.id.clone();
                let button = Button::new(SharedString::from(format!(
                    "rail-sign-in-{thread_id}-{}",
                    method.id
                )))
                .label(method.name.clone())
                .small();
                let button = if index == 0 {
                    button.primary()
                } else {
                    button.outline()
                };
                button
                    .on_click(move |_, _, cx| {
                        let method_id = method_id.clone();
                        thread.update(cx, |thread, cx| thread.authenticate(method_id, cx));
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::attention().opacity(0.35))
            .bg(palette::attention().opacity(0.05))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(format!("{title} · {harness}")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(palette::text())
                    .child(icon(IconName::CircleUser).text_color(palette::muted()))
                    .child(format!("Sign in to {harness}")),
            )
            .child(h_flex().gap_1p5().flex_wrap().children(buttons))
            .into_any_element()
    }

    /// The tab the rail shows: swarm tabs only apply to swarm threads.
    fn effective_rail_tab(&self, cx: &App) -> RailTab {
        match self.rail_tab {
            RailTab::Agents | RailTab::Tasks if self.active_swarm(cx).is_none() => RailTab::Changes,
            RailTab::Thread if self.active_swarm(cx).is_some() => RailTab::Agents,
            tab => tab,
        }
    }

    /// Makes the active folder's panel for the rail's current tab, if needed.
    fn rail_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        let root = self.active_thread(cx)?.read(cx).root.clone();
        match self.effective_rail_tab(cx) {
            tab @ (RailTab::Agents | RailTab::Tasks) => {
                let swarm = self.active_swarm(cx)?;
                if !self.swarm_panels.contains_key(&swarm) {
                    let swarms = self.swarms.clone();
                    let panel = cx.new(|cx| SwarmPanel::new(swarm, swarms, window, cx));
                    self._subscriptions.push(cx.subscribe_in(
                        &panel,
                        window,
                        |this, _, event: &SwarmPanelEvent, window, cx| match event {
                            SwarmPanelEvent::Open(thread) => this.activate(*thread, window, cx),
                        },
                    ));
                    self.swarm_panels.insert(swarm, panel);
                }
                let panel = self.swarm_panels.get(&swarm)?.clone();
                let tab = if tab == RailTab::Tasks {
                    SwarmTab::Tasks
                } else {
                    SwarmTab::Agents
                };
                panel.update(cx, |panel, _| panel.tab = tab);
                Some(panel.into())
            }
            RailTab::Changes => {
                let panel = self
                    .changes
                    .entry(root.clone())
                    .or_insert_with(|| cx.new(|cx| ChangesPanel::new(root, window, cx)))
                    .clone();
                Some(panel.into())
            }
            RailTab::Files => {
                if !self.files.contains_key(&root) {
                    let panel = cx.new(|_| FilesPanel::new(root.clone()));
                    let folder = root.clone();
                    self._subscriptions.push(cx.subscribe_in(
                        &panel,
                        window,
                        move |this, _, event: &FilesEvent, _, cx| match event {
                            FilesEvent::Open(path) => {
                                this.open_preview(folder.clone(), path.clone(), None, cx)
                            }
                        },
                    ));
                    self.files.insert(root.clone(), panel);
                }
                self.files.get(&root).map(|panel| panel.clone().into())
            }
            RailTab::Thread => None,
        }
    }

    fn open_preview(
        &mut self,
        root: PathBuf,
        path: String,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let preview = cx.new(|_| FilePreview::new(root, path, line));
        self._subscriptions
            .push(cx.subscribe(&preview, |this, _, event, cx| match event {
                PreviewEvent::Close => {
                    this.preview = None;
                    cx.notify();
                }
            }));
        self.preview = Some(preview);
        cx.notify();
    }

    /// The folder file search and previews use: the active thread's, else the
    /// first project's.
    fn current_root(&self, cx: &App) -> Option<PathBuf> {
        self.active_thread(cx)
            .map(|thread| thread.read(cx).root.clone())
            .or_else(|| self.projects.first().map(|project| project.root.clone()))
    }

    fn toggle_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        } else {
            self.open_palette(window, cx);
        }
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let threads: Vec<PaletteThread> = self
            .projects
            .iter()
            .flat_map(|project| {
                project.threads.iter().map(|thread| {
                    let thread = thread.read(cx);
                    PaletteThread {
                        id: thread.id,
                        title: thread.display_title().to_string(),
                        detail: format!("{} · {}", project.name, thread.harness.name),
                    }
                })
            })
            .collect();
        let root = self.current_root(cx);
        let palette = cx.new(|cx| Palette::new(threads, root, window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &palette,
            window,
            |this, _, event: &PaletteEvent, window, cx| match event {
                PaletteEvent::Dismiss => this.close_palette(window, cx),
                PaletteEvent::Pick(target) => {
                    let target = target.clone();
                    this.close_palette(window, cx);
                    this.run_palette_target(target, window, cx);
                }
            },
        ));
        self.palette = Some(palette);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_none() {
            return;
        }
        match self.active.and_then(|id| self.views.get(&id)) {
            Some(view) => view.update(cx, |view, cx| view.focus_composer(window, cx)),
            None => self.focus_handle.focus(window, cx),
        }
        cx.notify();
    }

    fn run_palette_target(
        &mut self,
        target: PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            PaletteTarget::Thread(id) => self.activate(id, window, cx),
            PaletteTarget::File { path, line } => {
                if let Some(root) = self.current_root(cx) {
                    self.open_preview(root, path, line, cx);
                }
            }
            PaletteTarget::Action(action) => match action {
                PaletteAction::NewThread => self.new_thread(&NewThread, window, cx),
                PaletteAction::NewSwarm => self.new_swarm(&NewSwarm, window, cx),
                PaletteAction::OpenSettings => {
                    if self.settings.is_none() {
                        self.toggle_settings(&OpenSettings, window, cx)
                    }
                }
                PaletteAction::OpenProject => self.open_project(&OpenProject, window, cx),
                PaletteAction::ToggleSidebar => {
                    self.sidebar_open = !self.sidebar_open;
                    cx.notify();
                }
                PaletteAction::ToggleRail => {
                    self.rail_open = !self.rail_open;
                    cx.notify();
                }
                PaletteAction::ShowChanges => {
                    self.rail_open = true;
                    self.set_rail_tab(RailTab::Changes, cx);
                }
                PaletteAction::ShowFiles => {
                    self.rail_open = true;
                    self.set_rail_tab(RailTab::Files, cx);
                }
                PaletteAction::StopTurn => {
                    if let Some(thread) = self.active_thread(cx) {
                        thread.update(cx, |thread, cx| thread.cancel(cx));
                    }
                }
            },
        }
    }

    /// Starts a swarm in the active project as if from the sheet
    /// (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_swarm(
        &mut self,
        goal: String,
        kind: SwarmKind,
        agents: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .active_project(cx)
            .or_else(|| self.projects.first().map(|project| project.id))
        else {
            return;
        };
        if goal.trim().is_empty() {
            // Just show the sheet.
            self.open_swarm_sheet(project, window, cx);
            if let Some(sheet) = &self.swarm_sheet {
                sheet.update(cx, |sheet, cx| {
                    sheet.set_goal(
                        "Add a parser for the config format, with tests and docs.",
                        kind,
                        agents,
                        window,
                        cx,
                    )
                });
            }
            return;
        }
        let harness = AppState::global(cx).default_harness();
        let root = self
            .projects
            .iter()
            .find(|p| p.id == project)
            .map(|p| p.root.clone());
        let can_branch = root
            .and_then(|root| helm_git::Repo::discover(&root))
            .is_some_and(|repo| repo.has_commits());
        self.start_swarm(
            SwarmPlan {
                project,
                kind,
                goal,
                harnesses: vec![harness; agents.clamp(1, crate::swarm_view::MAX_AGENTS)],
                worktrees: can_branch,
                max_workers: agents.clamp(1, crate::swarm_view::MAX_AGENTS) as u32,
                merge_policy: if std::env::var("HELM_DEV_LEAD_MERGES")
                    .is_ok_and(|value| value == "1")
                {
                    helm_core::swarm::MergePolicy::LeadMerges
                } else {
                    helm_core::swarm::MergePolicy::AskHuman
                },
            },
            window,
            cx,
        );
    }

    /// Opens the Agents page, on the registry tab with `query` when given
    /// (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_settings(
        &mut self,
        query: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_none() {
            self.toggle_settings(&OpenSettings, window, cx);
        }
        if let (Some(query), Some(settings)) = (query, &self.settings) {
            settings.update(cx, |settings, cx| settings.dev_search(query, window, cx));
        }
    }

    /// Opens the palette with a query typed in (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_palette(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            self.open_palette(window, cx);
        }
        if let Some(palette) = &self.palette {
            palette.update(cx, |palette, cx| palette.type_query(query, window, cx));
        }
    }

    fn set_rail_tab(&mut self, tab: RailTab, cx: &mut Context<Self>) {
        self.rail_tab = tab;
        if tab == RailTab::Changes
            && let Some(thread) = self.active_thread(cx)
            && let Some(panel) = self.changes.get(&thread.read(cx).root)
        {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        cx.notify();
    }

    fn render_rail(&self, panel: Option<AnyView>, cx: &mut Context<Self>) -> AnyElement {
        let asks = self.pending_asks(cx);
        let sign_ins = self.pending_sign_ins(cx);
        let (paused, inbox, merges) = {
            let swarms = self.swarms.read(cx);
            (
                swarms.paused(),
                swarms.human_inbox(),
                swarms.merge_requests(),
            )
        };
        let count = asks.len() + sign_ins.len() + paused.len() + inbox.len() + merges.len();
        let mut cards: Vec<AnyElement> = paused
            .into_iter()
            .map(|(swarm, title, reason)| self.render_paused_swarm(swarm, title, reason, cx))
            .collect();
        cards.extend(
            sign_ins
                .into_iter()
                .map(|thread| self.render_sign_in_ask(thread, cx)),
        );
        cards.extend(asks.into_iter().map(|ask| self.render_ask(ask, cx)));
        cards.extend(
            merges
                .into_iter()
                .map(|(swarm, request)| self.render_merge_request(swarm, request, cx)),
        );
        cards.extend(
            inbox
                .into_iter()
                .map(|(swarm, message)| self.render_human_message(swarm, message, cx)),
        );

        let mut details: Vec<(String, String)> = Vec::new();
        if let Some(thread) = self.active_thread(cx) {
            let thread = thread.read(cx);
            details.push(("Status".into(), thread.status.label().into()));
            details.push(("Harness".into(), thread.harness.name.clone()));
            if let Some(agent) = &thread.agent_name {
                details.push(("Agent".into(), agent.clone()));
            }
            for option in &thread.transcript.config {
                if let ConfigKind::Select { .. } = option.kind {
                    details.push((option.name.clone(), option.current_label()));
                }
            }
            details.push(("Folder".into(), thread.root.display().to_string()));
            if let Some(usage) = &thread.transcript.usage {
                if usage.context_size > 0 {
                    details.push((
                        "Context".into(),
                        format!(
                            "{} of {} tokens ({}%)",
                            items::compact_tokens(usage.used_tokens),
                            items::compact_tokens(usage.context_size),
                            (usage.used_tokens * 100 / usage.context_size.max(1)).min(100)
                        ),
                    ));
                }
                if let Some((amount, currency)) = &usage.cost {
                    details.push(("Cost".into(), format!("{amount:.2} {currency}")));
                }
            }
            if let Some(totals) = thread.transcript.token_totals() {
                details.push(("Tokens in this thread".into(), items::usage_label(&totals)));
            }
        }

        v_flex()
            .id("rail")
            .h_full()
            .w(px(336.))
            .flex_shrink_0()
            .bg(palette::panel())
            .border_l_1()
            .border_color(palette::hairline())
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if count > 0 {
                                palette::attention()
                            } else {
                                palette::subtle()
                            })
                            .child(icon(IconName::ShieldAlert))
                            .child(if count > 0 {
                                format!("Needs you · {count}")
                            } else {
                                "Nothing is waiting on you".to_string()
                            }),
                    )
                    .children(cards),
            )
            .child(self.render_rail_tabs(cx))
            .children(panel)
            .when(
                self.effective_rail_tab(cx) == RailTab::Thread && !details.is_empty(),
                |rail| {
                    rail.child(v_flex().gap_3().children(details.into_iter().map(
                        |(label, value)| {
                            v_flex()
                                .gap_0p5()
                                .child(div().text_xs().text_color(palette::subtle()).child(label))
                                .child(div().text_sm().text_color(palette::text()).child(value))
                        },
                    )))
                },
            )
            .into_any_element()
    }

    fn render_rail_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.effective_rail_tab(cx);
        let in_swarm = self.active_swarm(cx).is_some();
        let tab = |label: &'static str, which: RailTab, cx: &mut Context<Self>| {
            let selected = current == which;
            div()
                .id(label)
                .flex_1()
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .text_xs()
                .cursor_pointer()
                .when(selected, |tab| {
                    tab.bg(palette::selected())
                        .text_color(palette::text())
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |tab| {
                    tab.text_color(palette::muted())
                        .hover(|style| style.text_color(palette::text()))
                })
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_rail_tab(which, cx)),
                )
                .child(label)
        };
        h_flex()
            .w_full()
            .gap_1()
            .p(px(3.))
            .rounded_lg()
            .bg(palette::base())
            .when(in_swarm, |tabs| {
                tabs.child(tab("Agents", RailTab::Agents, cx)).child(tab(
                    "Tasks",
                    RailTab::Tasks,
                    cx,
                ))
            })
            .child(tab("Changes", RailTab::Changes, cx))
            .child(tab("Files", RailTab::Files, cx))
            .when(!in_swarm, |tabs| {
                tabs.child(tab("Thread", RailTab::Thread, cx))
            })
            .into_any_element()
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Icon::new(IconName::UsersRound)
                    .size(px(32.))
                    .text_color(palette::subtle()),
            )
            .child(div().text_lg().text_color(palette::text()).child("Helm"))
            .map(|welcome| {
                match self
                    .projects
                    .first()
                    .map(|project| (project.id, project.name.clone()))
                {
                    // A project is open: start something in it.
                    Some((project, name)) => welcome
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette::muted())
                                .child(format!("Start a thread or a swarm in {name}.")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("welcome-thread")
                                        .label("New thread")
                                        .icon(Icon::new(IconName::SquarePen))
                                        .primary()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.new_thread_in(project, window, cx)
                                            },
                                        )),
                                )
                                .child(
                                    Button::new("welcome-swarm")
                                        .label("New swarm")
                                        .icon(Icon::new(IconName::UsersRound))
                                        .outline()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.open_swarm_sheet(project, window, cx)
                                            },
                                        )),
                                ),
                        ),
                    None => welcome
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette::muted())
                                .child("Open a project to start a thread with any agent."),
                        )
                        .child(
                            Button::new("welcome-open")
                                .label("Open Project…")
                                .primary()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.open_project(&OpenProject, window, cx)
                                })),
                        ),
                }
            })
            .into_any_element()
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_view = self.active.and_then(|id| self.views.get(&id)).cloned();
        let waiting = self.waiting_count(cx);
        let title_bar = self.render_title_bar(waiting, cx);
        let sidebar = self.sidebar_open.then(|| self.render_sidebar(cx));
        let rail = if self.rail_open {
            let panel = self.rail_panel(window, cx);
            Some(self.render_rail(panel, cx))
        } else {
            None
        };
        let center = match (self.settings.clone(), self.preview.clone(), active_view) {
            (Some(settings), _, _) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(settings)
                .into_any_element(),
            (None, Some(preview), _) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(preview)
                .into_any_element(),
            (None, None, Some(view)) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(view)
                .into_any_element(),
            (None, None, None) => self.render_welcome(cx),
        };
        let background = cx.theme().colors.background;
        let palette_overlay = self.palette.clone().map(|palette| {
            div()
                .id("palette-scrim")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(96.))
                .bg(palette::scrim())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_palette(window, cx)
                    }),
                )
                .child(
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(palette),
                )
        });

        let sheet_overlay = self.swarm_sheet.clone().map(|sheet| {
            div()
                .id("sheet-scrim")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(80.))
                .bg(palette::scrim())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_swarm_sheet(window, cx)
                    }),
                )
                .child(
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(sheet),
                )
        });

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(background)
            .text_color(palette::text())
            .on_action(cx.listener(Self::open_project))
            .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::close_thread))
            .on_action(cx.listener(Self::toggle_palette))
            .on_action(cx.listener(Self::new_swarm))
            .on_action(cx.listener(Self::toggle_settings))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.sidebar_open = !this.sidebar_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRail, _, cx| {
                this.rail_open = !this.rail_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.swarm_sheet.is_some() {
                    this.close_swarm_sheet(window, cx);
                } else if this.settings.is_some() {
                    this.close_settings(window, cx);
                } else if this.preview.take().is_some() {
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &StopTurn, _, cx| {
                if let Some(thread) = this.active_thread(cx) {
                    thread.update(cx, |thread, cx| thread.cancel(cx));
                }
            }))
            .on_action(
                cx.listener(|this, _: &PreviousThread, window, cx| this.cycle(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextThread, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                if let Some(view) = this.active.and_then(|id| this.views.get(&id)) {
                    view.update(cx, |view, cx| view.focus_composer(window, cx));
                }
            }))
            .child(title_bar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .children(sidebar)
                    .child(center)
                    .children(rail),
            )
            .children(sheet_overlay)
            .children(palette_overlay)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RailTab {
    Agents,
    Tasks,
    Changes,
    Files,
    Thread,
}

/// The project to open at launch: a path argument, or the working directory
/// when Helm is started from a terminal inside a project.
fn initial_project() -> Option<PathBuf> {
    if let Some(arg) = std::env::args().nth(1) {
        let path = PathBuf::from(arg);
        if path.is_dir() {
            return path.canonicalize().ok();
        }
    }
    let cwd = std::env::current_dir().ok()?;
    let is_root = cwd.parent().is_none();
    let is_home = dirs::home_dir().is_some_and(|home| home == cwd);
    (!is_root && !is_home).then_some(cwd)
}

/// On first run, adds the project folders Helm 1 knew about.
fn import_legacy_projects(store: &Store) {
    const DONE: &str = "import.helm1_projects";
    if store.setting(DONE).ok().flatten().is_some() {
        return;
    }
    // Only a fresh database gets the import.
    if !store
        .load_projects()
        .is_ok_and(|projects| projects.is_empty())
    {
        store.set_setting(DONE, "1");
        return;
    }
    let legacy = store.path().with_file_name("state.db");
    let now = now_ms();
    for root in helm_store::legacy_project_roots(&legacy) {
        store.save_project(ProjectRecord {
            id: ProjectId::new(),
            name: project_name(&root),
            root,
            collapsed: true,
            created_at: now,
            last_opened_at: now,
        });
    }
    store.set_setting(DONE, "1");
    store.flush();
}

fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| root.display().to_string())
}
