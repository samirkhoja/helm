//! The main window: sidebar of projects and threads, the active thread, and
//! the rail with everything that needs you.

mod board;
mod cto;
pub mod remote;
mod remote_board;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::text::TextView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, TitleBar, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::swarm::{DEFAULT_HANDLES, Swarm, SwarmAgent, SwarmKind, SwarmRole, SwarmState};
use helm_core::{ConfigKind, PermissionKind, PermissionRequest, ProjectId, SwarmId, ThreadId};
use helm_store::{ProjectRecord, Store, ThreadRecord, now_ms};

use self::board::Page;
use crate::actions::{
    CloseThread, Dismiss, FocusComposer, NewSwarm, NewThread, NextThread, OpenPalette, OpenProject,
    OpenSettings, PreviousThread, StopTurn, ToggleBoard, ToggleRail, ToggleSidebar,
};
use crate::app_state::AppState;
use crate::arch::architecture;
use crate::arch_view::{ArchEvent, ArchPanel};
use crate::board_view::{BoardView, DraggedSide, Side, allow_rule_button, save_side_width};
use crate::boards::Boards;
use crate::changes::ChangesPanel;
use crate::command_palette::{Palette, PaletteAction, PaletteEvent, PaletteTarget, PaletteThread};
use crate::cto::Cto;
use crate::cto_view::CtoView;
use crate::file_links::{self, Found};
use crate::files::{FilePreview, FilesEvent, FilesPanel};
use crate::harness_settings::{HarnessSettings, SettingsEvent, SettingsTab};
use crate::items::{self, icon};
use crate::login_terminal::{LoginEvent, LoginRequest, LoginTerminal, login_label};
use crate::notify::{self, Alert, Moment, Notifier, Target};
use crate::simulator;
use crate::swarm_view::mcp_chip;
use crate::swarm_view::{
    SwarmPanel, SwarmPanelEvent, SwarmPlan, SwarmSheet, SwarmSheetEvent, SwarmTab, swarm_agent_look,
};
use crate::swarms::{self, Membership, Swarms, SwarmsGlobal};
use crate::terminal::TerminalView;
use crate::theme::palette;
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};
use crate::thread_view::{ThreadView, ThreadViewEvent};

/// How often relative times ("2m") and waiting ages refresh.
const CLOCK_TICK: Duration = Duration::from_secs(30);
/// The sidebar's width, which the toolbar's left part matches.
const SIDEBAR_WIDTH: f32 = 264.;
/// The side rail's width until it is dragged, and the narrowest it goes.
const RAIL_WIDTH: f32 = 336.;
const RAIL_MIN_WIDTH: f32 = 280.;
/// Room the thread keeps when the rail is dragged wider.
const CENTER_MIN_WIDTH: f32 = 560.;
const RAIL_WIDTH_SETTING: &str = "layout.rail_width";
/// How long a folder's branch, once looked up, is taken as current.
const BRANCH_FRESH: Duration = Duration::from_secs(5);

struct Project {
    id: ProjectId,
    name: SharedString,
    root: PathBuf,
    threads: Vec<Entity<ThreadModel>>,
    /// Archived threads, most recently archived first.
    archived: Vec<ArchivedThread>,
    /// The Archived list is open.
    show_archived: bool,
    collapsed: bool,
    created_at: i64,
}

/// A thread in a project's Archived list.
struct ArchivedThread {
    record: ThreadRecord,
    title: SharedString,
    harness: SharedString,
    archived_at: i64,
}

impl ArchivedThread {
    fn new(record: ThreadRecord, archived_at: i64, cx: &App) -> Self {
        let title = record
            .title
            .clone()
            .unwrap_or_else(|| "New thread".into())
            .into();
        let harness = AppState::global(cx)
            .harness_or_unknown(&record.harness_id)
            .name
            .into();
        Self {
            record,
            title,
            harness,
            archived_at,
        }
    }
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

/// What a running thread is doing now: its latest tool call still under way.
pub(crate) fn thread_activity(thread: &ThreadModel) -> Option<String> {
    let transcript = &thread.transcript;
    for item in transcript.items().iter().rev() {
        match item {
            helm_core::Item::Tool(call)
                if matches!(
                    call.status,
                    helm_core::ToolStatus::InProgress | helm_core::ToolStatus::Pending
                ) =>
            {
                return Some(call.title.clone());
            }
            helm_core::Item::User { .. } | helm_core::Item::TurnEnd { .. } => return None,
            _ => {}
        }
    }
    None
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

/// Something only the human can move along: a card in "Waiting on you", here
/// and on a paired phone.
enum Waiting {
    PausedSwarm {
        swarm: SwarmId,
        title: String,
        reason: String,
    },
    SignIn(Entity<ThreadModel>),
    Ask(PendingAsk),
    Merge(SwarmId, helm_core::swarm::MergeRequest),
    Message(SwarmId, helm_core::swarm::SwarmMessage),
    Issue(board::WaitingIssue),
}

pub struct Workspace {
    projects: Vec<Project>,
    views: HashMap<ThreadId, Entity<ThreadView>>,
    active: Option<ThreadId>,
    sidebar_open: bool,
    /// What each folder (a project's root or a worktree) keeps.
    folders: HashMap<PathBuf, Folder>,
    rail_open: bool,
    /// The rail's width as last dragged; kept between runs.
    rail_width: Pixels,
    /// The Arch tab fills the window, for as long as it's the one showing.
    arch_full: bool,
    /// The "Waiting on you" tab, which belongs to no folder: whether it's
    /// open, and whether it's the one showing.
    waiting_tab: bool,
    waiting_selected: bool,
    /// The command palette, while open.
    palette: Option<Entity<Palette>>,
    /// The Agents settings page, shown in place of the thread while open.
    settings: Option<Entity<HarnessSettings>>,
    /// The sign-in terminal, while open.
    login: Option<Entity<LoginTerminal>>,
    /// The swarm coordinator.
    swarms: Entity<Swarms>,
    /// Each project's board, and what runs them.
    boards: Entity<Boards>,
    board_views: HashMap<ProjectId, Entity<BoardView>>,
    /// What learns how the human decides, and its page once it was opened.
    cto: Entity<Cto>,
    cto_view: Option<Entity<CtoView>>,
    /// What's shown in place of the thread.
    page: Option<Page>,
    /// The New swarm sheet, while open.
    swarm_sheet: Option<Entity<SwarmSheet>>,
    swarm_panels: HashMap<SwarmId, Entity<SwarmPanel>>,
    collapsed_swarms: HashSet<SwarmId>,
    /// Tells the human about threads while Helm is in the background.
    notifier: Notifier,
    focus_handle: FocusHandle,
    _clock: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::open(initial_project(), window, cx)
    }

    /// A workspace at `project`, or where the human left off.
    fn open(project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let arch = architecture(cx);
        let watch_arch = cx.observe(&arch, |_, _, cx| cx.notify());
        let archived = cx.subscribe_in(
            &swarms,
            window,
            |this, _, event: &swarms::SwarmRemoved, window, cx| {
                this.swarm_removed(event.swarm, &event.threads, window, cx)
            },
        );
        let workers = cx.subscribe_in(
            &swarms,
            window,
            |this, _, event: &swarms::WorkerWanted, window, cx| {
                this.spawn_worker_thread(event.swarm, event.handle.clone(), window, cx)
            },
        );
        let (boards, board_watch) = board::start(window, cx);
        let (cto, cto_watch) = cto::start(cx);
        boards.update(cx, |boards, cx| boards.follow_cto(&cto, cx));
        let mut watches = vec![watch_swarms, watch_arch, workers, archived, cto_watch];
        watches.extend(board_watch);
        let mut workspace = Self {
            projects: Vec::new(),
            views: HashMap::new(),
            active: None,
            sidebar_open: true,
            folders: HashMap::new(),
            rail_open: false,
            rail_width: px(saved_rail_width(cx)),
            arch_full: false,
            waiting_tab: false,
            waiting_selected: false,
            palette: None,
            settings: None,
            login: None,
            swarms,
            boards,
            board_views: HashMap::new(),
            cto,
            cto_view: None,
            page: None,
            swarm_sheet: None,
            swarm_panels: HashMap::new(),
            collapsed_swarms: HashSet::new(),
            notifier: Notifier::default(),
            focus_handle: cx.focus_handle(),
            _clock: clock,
            _subscriptions: watches,
        };
        workspace.listen_for_notices(window, cx);
        workspace.restore(window, cx);

        // Open the project Helm was started in, at its latest thread; else the
        // latest thread anywhere.
        let initial = project.map(|root| workspace.add_project(root, cx));
        let own = |thread: &Entity<ThreadModel>| thread.read(cx).issue.is_none();
        let latest = match initial {
            Some(project) => workspace
                .projects
                .iter()
                .find(|p| p.id == project)
                .and_then(|p| p.threads.iter().find(|thread| own(thread)).cloned()),
            None => workspace
                .projects
                .iter()
                .flat_map(|p| p.threads.iter())
                .filter(|thread| own(thread))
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
    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                archived: Vec::new(),
                show_archived: false,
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
        match store.load_archived_threads() {
            Ok(archived) => {
                for (record, archived_at) in archived {
                    let archived = ArchivedThread::new(record, archived_at, cx);
                    if let Some(project) = self
                        .projects
                        .iter_mut()
                        .find(|p| p.id == archived.record.project_id)
                    {
                        project.archived.push(archived);
                    }
                }
            }
            Err(error) => tracing::error!("{error:#}; starting without archived threads"),
        }
        match store.load_swarms() {
            Ok(saved) => self
                .swarms
                .update(cx, |swarms, cx| swarms.restore(saved, cx)),
            Err(error) => tracing::error!("{error:#}; starting without saved swarms"),
        }
        match store.load_boards() {
            Ok(saved) => self
                .boards
                .update(cx, |boards, cx| boards.restore(saved, cx)),
            Err(error) => tracing::error!("{error:#}; starting without saved boards"),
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
            let issue = self
                .boards
                .update(cx, |boards, cx| boards.attach_thread(&thread, cx));
            if issue.is_some() {
                thread.update(cx, |thread, _| thread.issue = issue);
            }
            self.track(&thread, window, cx);
        }
        self.boards.update(cx, |boards, cx| boards.catch_up(cx));
        match store.load_cto() {
            Ok(saved) => {
                let settings = crate::cto::saved_settings(&store);
                self.cto
                    .update(cx, |cto, cx| cto.restore(saved, settings, cx));
                match store.logged_switches() {
                    Ok(said) => self
                        .boards
                        .update(cx, |boards, cx| boards.log_from(said, cx)),
                    Err(error) => tracing::error!("{error:#}; the log won't say who decides"),
                }
            }
            Err(error) => tracing::error!("{error:#}; starting without what the CTO knows"),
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
            archived: Vec::new(),
            show_archived: false,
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

    fn track(&mut self, thread: &Entity<ThreadModel>, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions.push(cx.subscribe_in(
            thread,
            window,
            |this, thread, event: &ThreadModelEvent, window, cx| {
                if let ThreadModelEvent::LoginRequested(request) = event {
                    this.open_login(request.clone(), window, cx);
                    return;
                }
                if let ThreadModelEvent::Attention(moment) = event {
                    this.note_attention(thread, moment.clone(), window, cx);
                    return;
                }
                if matches!(event, ThreadModelEvent::Status) {
                    this.thread_status_changed(thread, cx);
                }
                // Work finished in the thread you're looking at is already read.
                if this.active == Some(thread.read(cx).id)
                    && this.page.is_none()
                    && thread.read(cx).unread
                {
                    thread.update(cx, |thread, cx| thread.mark_read(cx));
                }
                // The agent may have changed files; update its folder's Changes.
                if matches!(event, ThreadModelEvent::Status)
                    && thread.read(cx).status == ThreadStatus::Idle
                    && let Some(panel) = this
                        .folders
                        .get(&thread.read(cx).root)
                        .and_then(|folder| folder.changes.as_ref())
                {
                    panel.update(cx, |panel, cx| panel.refresh(cx));
                }
                // And its map, by a merge or a checkout.
                if matches!(event, ThreadModelEvent::Status)
                    && thread.read(cx).status == ThreadStatus::Idle
                {
                    let root = thread.read(cx).root.clone();
                    architecture(cx).update(cx, |arch, cx| arch.refresh(&root, cx));
                }
                cx.notify();
            },
        ));
    }

    /// Brings Helm forward on what a clicked notification was about, tells
    /// the notifier when the human is back, and follows the setting.
    fn listen_for_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.entity().downgrade();
        let handle = window.window_handle();
        cx.on_system_notification_response(move |response, cx| {
            let target = notify::target(&response.tag);
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                let _ = workspace.update(cx, |this, cx| this.open_notice(target, window, cx));
            });
            cx.activate(true);
        });
        // What had the keyboard can go out of view with a page's side; without
        // this, no shortcut would work until something is clicked.
        self._subscriptions
            .push(cx.on_focus_lost(window, |this, window, cx| {
                if this.page.is_some() {
                    this.focus_handle.focus(window, cx);
                }
            }));
        self._subscriptions
            .push(cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.came_back(cx);
                }
            }));
        self._subscriptions
            .push(cx.observe_global_in::<AppState>(window, |this, _, cx| {
                if !AppState::global(cx).notifications() {
                    this.notifier.coalescer.back();
                    this.notifier.flush = None;
                }
                this.sync_badge(cx);
            }));
    }

    /// The human is looking at Helm again: what was queued for them is
    /// moot, and the thread in front has been seen.
    fn came_back(&mut self, cx: &mut Context<Self>) {
        self.notifier.coalescer.back();
        self.notifier.flush = None;
        if let Some(active) = self.active {
            self.notifier.opened(active, cx);
        }
    }

    fn open_notice(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Thread(id) if self.thread(id, cx).is_some() => {
                self.close_settings(window, cx);
                self.activate(id, window, cx);
            }
            Target::Waiting => self.open_waiting(cx),
            Target::Thread(_) | Target::App => {}
        }
    }

    fn thread_status_changed(&mut self, thread: &Entity<ThreadModel>, cx: &mut Context<Self>) {
        let (id, status) = {
            let thread = thread.read(cx);
            (thread.id, thread.status)
        };
        if status != ThreadStatus::NeedsApproval {
            self.notifier.answered(id, cx);
        }
        // Ask leave to post while the human is here to answer, before
        // there's anything to tell.
        if status.is_busy() && AppState::global(cx).notifications() {
            self.notifier.ask_permission();
        }
        self.sync_badge(cx);
    }

    /// Queues what `thread` has to tell, if it's worth telling now.
    fn note_attention(
        &mut self,
        thread: &Entity<ThreadModel>,
        moment: Moment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = thread.read(cx);
        let role = board::role_for_news(model);
        let enabled = AppState::global(cx).notifications();
        if !notify::should_tell(enabled, notify::in_front(window), role, &moment) {
            return;
        }
        let alert = Alert {
            thread: model.id,
            title: model.display_title().to_string(),
            moment,
        };
        tracing::debug!(
            "queued a notification: {}: {}",
            alert.title,
            alert.moment.body()
        );
        self.notifier.coalescer.push(alert, Instant::now());
        self.schedule_notices(window, cx);
    }

    /// Wakes up when the next notification is due, unless already set to
    /// wake up by then.
    fn schedule_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(due) = self.notifier.coalescer.due() else {
            return;
        };
        if self
            .notifier
            .flush
            .as_ref()
            .is_some_and(|(scheduled, _)| *scheduled <= due)
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(due.saturating_duration_since(Instant::now()))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.notifier.flush = None;
                this.post_notices(window, cx);
                this.schedule_notices(window, cx);
            });
        });
        self.notifier.flush = Some((due, task));
    }

    /// Posts the notifications that are due and still true.
    fn post_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if notify::in_front(window) || !AppState::global(cx).notifications() {
            self.notifier.coalescer.back();
            return;
        }
        // Each thread now: whether it's working, and whether it waits on an
        // approval.
        let now: HashMap<ThreadId, (bool, bool)> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .map(|thread| {
                let thread = thread.read(cx);
                (
                    thread.id,
                    (
                        thread.status.is_busy(),
                        thread.status == ThreadStatus::NeedsApproval,
                    ),
                )
            })
            .collect();
        let notices = self.notifier.coalescer.flush(Instant::now(), |alert| {
            now.get(&alert.thread)
                .is_some_and(|(busy, approval)| notify::still_true(&alert.moment, *busy, *approval))
        });
        self.notifier.post(notices, cx);
    }

    /// Shows how many threads wait on an approval on the Dock icon.
    fn sync_badge(&mut self, cx: &App) {
        let waiting = if AppState::global(cx).notifications() {
            self.projects
                .iter()
                .flat_map(|project| project.threads.iter())
                .filter(|thread| thread.read(cx).status == ThreadStatus::NeedsApproval)
                .count()
        } else {
            0
        };
        self.notifier.show_waiting(waiting);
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
        // A new thread nobody has written in yet is reused, rather than
        // making another empty one.
        if let Some(unused) = project
            .threads
            .iter()
            .find(|thread| thread.read(cx).is_new())
        {
            let id = unused.read(cx).id;
            self.activate(id, window, cx);
            return;
        }
        let harness = AppState::global(cx).default_harness();
        let (name, root) = (project.name.clone(), project.root.clone());
        let thread = cx.new(|_| ThreadModel::new(project_id, name, root, harness));
        let id = thread.read(cx).id;
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) {
            project.threads.insert(0, thread.clone());
        }
        self.track(&thread, window, cx);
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
                SettingsEvent::Login(request) => this.open_login(request.clone(), window, cx),
                SettingsEvent::KeySaved(harness) => this.retry_sign_ins(harness, cx),
                SettingsEvent::SignedOut(harness) => this.stop_signed_out(harness, cx),
            },
        ));
        self.settings = Some(settings);
        cx.notify();
    }

    /// Opens settings at the Remote access tab.
    pub fn show_remote_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_none() {
            self.toggle_settings(&OpenSettings, window, cx);
        }
        if let Some(settings) = &self.settings {
            settings.update(cx, |settings, cx| {
                settings.tab = SettingsTab::Remote;
                cx.notify();
            });
        }
    }

    fn open_login(&mut self, request: LoginRequest, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = cx.new(|cx| LoginTerminal::new(request, window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &terminal,
            window,
            |this, terminal, event: &LoginEvent, window, cx| match event {
                LoginEvent::Closed => {
                    let harness = terminal.read(cx).request.harness.clone();
                    this.login = None;
                    this.retry_sign_ins(&harness, cx);
                    if let Some(view) = this.active.and_then(|id| this.views.get(&id)) {
                        view.update(cx, |view, cx| view.focus_composer(window, cx));
                    }
                    cx.notify();
                }
            },
        ));
        self.login = Some(terminal);
        cx.notify();
    }

    /// The user may have signed in to `harness`: threads waiting on it retry.
    fn retry_sign_ins(&mut self, harness: &str, cx: &mut Context<Self>) {
        let waiting: Vec<Entity<ThreadModel>> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .filter(|thread| {
                let thread = thread.read(cx);
                thread.harness.id == harness && thread.needs_sign_in()
            })
            .cloned()
            .collect();
        for thread in waiting {
            thread.update(cx, |thread, cx| thread.retry_after_sign_in(cx));
        }
    }

    /// After signing out of `harness`, its idle agents stop, so each
    /// thread's next message asks the user to sign in again.
    fn stop_signed_out(&mut self, harness: &str, cx: &mut Context<Self>) {
        let threads: Vec<Entity<ThreadModel>> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .filter(|thread| thread.read(cx).harness.id == harness)
            .cloned()
            .collect();
        for thread in threads {
            thread.update(cx, |thread, cx| thread.stop_after_sign_out(cx));
        }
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
        let sheet = cx.new(|cx| SwarmSheet::new(project, name, root, can_branch, window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &SwarmSheetEvent, window, cx| match event {
                SwarmSheetEvent::Cancel => this.close_swarm_sheet(window, cx),
                SwarmSheetEvent::Start(plan) => {
                    let plan = SwarmPlan::clone(plan);
                    this.close_swarm_sheet(window, cx);
                    this.start_swarm(plan, true, window, cx).detach();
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
    /// threads, and starts its first agent: the lead, or the first peer,
    /// whose thread this returns. With `show`, it opens here.
    fn start_swarm(
        &mut self,
        plan: SwarmPlan,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<ThreadId>> {
        let Some(project) = self.projects.iter().find(|p| p.id == plan.project) else {
            return Task::ready(None);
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
        if let Some(workers) = &plan.workers {
            swarm.settings.worker_harness = Some(workers.harness.id.clone());
            swarm.settings.worker_model = workers.model.clone();
            swarm.settings.worker_reasoning = workers.reasoning.clone();
        }
        let slug = swarms::slug(&swarm.title, swarm.id);
        let folder = plan
            .worktrees
            .then(|| swarms::worktree_folder(&project_name, &slug))
            .flatten();
        let led = plan.kind == SwarmKind::Orchestrated;
        let count = if led { 1 } else { plan.agents.len() };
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
        cx.spawn_in(window, async move |this, cx| {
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
            this.update_in(cx, |this, window, cx| {
                this.finish_swarm(swarm, plan, handles, made, show, window, cx)
            })
            .ok()
            .flatten()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_swarm(
        &mut self,
        mut swarm: Swarm,
        plan: SwarmPlan,
        handles: Vec<String>,
        worktrees: (Vec<(PathBuf, String)>, Option<String>, Option<String>),
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ThreadId> {
        let (made, error, base) = worktrees;
        // All agents get a worktree, or none do.
        let made = if error.is_some() { Vec::new() } else { made };
        let project = self.projects.iter().find(|p| p.id == plan.project)?;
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
        for (index, (handle, pick)) in handles.iter().zip(&plan.agents).enumerate() {
            let harness = &pick.harness;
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
                model: pick.model.clone(),
                reasoning: pick.reasoning.clone(),
                summary: None,
                worktree: worktree.as_ref().map(|(path, _)| path.clone()),
                branch: worktree.map(|(_, branch)| branch),
                phase: Default::default(),
                brief: None,
            });
            thread.update(cx, |thread, cx| {
                thread.title = Some(format!("@{handle}").into());
                thread.membership = Some(Membership {
                    swarm: swarm.id,
                    handle: handle.clone(),
                    role,
                });
                // Sent ahead of its first prompt (the kickoff, or mail).
                thread.choose_model_and_reasoning(
                    pick.model.as_deref(),
                    pick.reasoning.as_deref(),
                    cx,
                );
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
            self.track(thread, window, cx);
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
        let first = threads.first().map(|first| first.read(cx).id);
        if show {
            if let Some(first) = first {
                self.activate(first, window, cx);
            }
            self.open_tab(RailTab::Agents, cx);
        }
        cx.notify();
        first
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
                // The lead's picks, else the swarm's defaults for workers
                // (see `Swarm::worker_agent`), sent ahead of its brief.
                thread.update(cx, |thread, cx| {
                    thread.choose_model_and_reasoning(
                        agent.model.as_deref(),
                        agent.reasoning.as_deref(),
                        cx,
                    )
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
                this.track(&thread, window, cx);
                this.swarms.update(cx, |swarms, cx| {
                    swarms.worker_ready(swarm, &agent.handle, &thread, worktree, cx)
                });
                cx.notify();
            });
        });
        task.detach();
    }

    /// Drops an archived swarm's threads from the sidebar and views.
    /// A swarm was archived or deleted: its threads leave the sidebar.
    fn swarm_removed(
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
        // The workers' worktrees are gone, and their tabs with them.
        self.forget_unused_folders(cx);
        self.sync_badge(cx);
        cx.notify();
    }

    /// Forgets folders no project or thread uses any more (a removed
    /// project, a swarm's deleted worktrees). A terminal tab's shell ends
    /// with it.
    fn forget_unused_folders(&mut self, cx: &App) {
        let in_use: HashSet<PathBuf> = self
            .projects
            .iter()
            .flat_map(|project| {
                std::iter::once(project.root.clone()).chain(
                    project
                        .threads
                        .iter()
                        .map(|thread| thread.read(cx).root.clone()),
                )
            })
            .collect();
        self.folders.retain(|root, _| in_use.contains(root));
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
        // It's the thread they want to see.
        self.arch_full = false;
        self.page = None;
        // Views are made on first open; restored transcripts load then too.
        let view = match self.views.get(&id) {
            Some(view) => view.clone(),
            None => {
                let view = cx.new(|cx| ThreadView::new(thread.clone(), window, cx));
                self._subscriptions.push(cx.subscribe_in(
                    &view,
                    window,
                    |this, view, event: &ThreadViewEvent, window, cx| match event {
                        ThreadViewEvent::Run(command) => {
                            let root = view.read(cx).thread().read(cx).root.clone();
                            this.run_command(root, command.clone(), window, cx);
                        }
                        ThreadViewEvent::Issue(text) => {
                            let project = view.read(cx).thread().read(cx).project_id;
                            this.write_issue(project, text, window, cx);
                        }
                        ThreadViewEvent::Read(found) => {
                            let root = view.read(cx).thread().read(cx).root.clone();
                            this.open_found(root, found.clone(), cx);
                        }
                    },
                ));
                self.views.insert(id, view.clone());
                view
            }
        };
        thread.update(cx, |thread, cx| {
            thread.ensure_loaded(cx);
            thread.mark_read(cx);
            // So a new thread's model and settings can be chosen first.
            thread.learn_settings(cx);
        });
        if notify::in_front(window) {
            self.notifier.opened(id, cx);
        }
        view.update(cx, |view, cx| view.focus_composer(window, cx));
        let root = thread.read(cx).root.clone();
        // So the Arch tab can say what's waiting before it's opened.
        architecture(cx).update(cx, |arch, cx| arch.refresh(&root, cx));
        self.refresh_branch(root, cx);
        cx.notify();
    }

    /// Looks up the branch checked out in `root`, in the background, unless
    /// that was done a moment ago.
    fn refresh_branch(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let folder = self.folder(&root, cx);
        if folder
            .branch_checked
            .is_some_and(|checked| checked.elapsed() < BRANCH_FRESH)
        {
            return;
        }
        folder.branch_checked = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            let branch = cx
                .background_executor()
                .spawn({
                    let root = root.clone();
                    async move { helm_git::current_branch_at(&root) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let folder = this.folder(&root, cx);
                if folder.branch != branch {
                    folder.branch = branch;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Threads in sidebar order.
    fn ordered_threads(&self, cx: &App) -> Vec<ThreadId> {
        self.projects
            .iter()
            .filter(|project| !project.collapsed)
            .flat_map(|project| project.threads.iter().map(|thread| thread.read(cx)))
            // Those of a board's issues are opened from there.
            .filter(|thread| thread.issue.is_none())
            .map(|thread| thread.id)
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
        if self.page.is_some() {
            self.close_page(window, cx);
            return;
        }
        // An issue's thread belongs to its board.
        if let Some(seat) = self
            .active_thread(cx)
            .and_then(|thread| thread.read(cx).issue)
        {
            self.open_board(seat.project, None, window, cx);
            return;
        }
        let Some(active) = self.active else {
            return;
        };
        let order = self.ordered_threads(cx);
        let position = order.iter().position(|id| *id == active);
        // A swarm agent belongs to its swarm: closing only leaves its view.
        // Archiving it would leave the swarm delivering to a hidden thread.
        if self
            .thread(active, cx)
            .is_some_and(|thread| thread.read(cx).is_managed())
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
        // Closing archives the thread: it leaves the sidebar, its history stays.
        self.archive_thread(active, window, cx);
    }

    /// Archives a solo thread: its agent stops and it moves to its project's
    /// Archived list. (A swarm's agents belong to the swarm.)
    fn archive_thread(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let position = self
            .ordered_threads(cx)
            .iter()
            .position(|thread| *thread == id);
        for project in &mut self.projects {
            let Some(index) = project
                .threads
                .iter()
                .position(|thread| thread.read(cx).id == id)
            else {
                continue;
            };
            if project.threads[index].read(cx).is_managed() {
                return;
            }
            let thread = project.threads.remove(index);
            let title = thread.read(cx).display_title();
            let saved = thread.update(cx, |thread, cx| {
                let saved = thread.saved_record();
                thread.archive(cx);
                saved
            });
            // A thread that was never sent anything has nothing to keep.
            if let Some(record) = saved {
                project.archived.insert(
                    0,
                    ArchivedThread {
                        title,
                        ..ArchivedThread::new(record, now_ms(), cx)
                    },
                );
            }
        }
        self.drop_view(id, position, window, cx);
    }

    /// Asks before deleting a solo thread, live or archived.
    fn confirm_delete(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let title = match self.thread(id, cx) {
            Some(thread) if thread.read(cx).is_managed() => return,
            Some(thread) => thread.read(cx).display_title(),
            None => match self
                .projects
                .iter()
                .flat_map(|project| project.archived.iter())
                .find(|archived| archived.record.id == id)
            {
                Some(archived) => archived.title.clone(),
                None => return,
            },
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Delete “{title}”?"),
            Some("Its conversation is removed from Helm for good. This can't be undone."),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| this.delete_thread(id, window, cx));
            }
        })
        .detach();
    }

    /// Deletes a solo thread and its history, whether live or archived.
    fn delete_thread(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let position = self
            .ordered_threads(cx)
            .iter()
            .position(|thread| *thread == id);
        let store = AppState::global(cx).store().cloned();
        for project in &mut self.projects {
            if let Some(index) = project
                .threads
                .iter()
                .position(|thread| thread.read(cx).id == id)
            {
                if project.threads[index].read(cx).is_managed() {
                    return;
                }
                let thread = project.threads.remove(index);
                thread.update(cx, |thread, cx| thread.delete(cx));
            }
            if let Some(index) = project
                .archived
                .iter()
                .position(|archived| archived.record.id == id)
            {
                project.archived.remove(index);
                project.show_archived &= !project.archived.is_empty();
                if let Some(store) = &store {
                    store.delete_thread(id);
                }
            }
        }
        self.drop_view(id, position, window, cx);
    }

    /// Brings an archived thread back to the top of its project and opens it.
    fn restore_thread(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.archived.iter().any(|a| a.record.id == id))
        else {
            return;
        };
        let Some(index) = project.archived.iter().position(|a| a.record.id == id) else {
            return;
        };
        let archived = project.archived.remove(index);
        project.show_archived &= !project.archived.is_empty();
        if let Some(store) = AppState::global(cx).store() {
            store.unarchive_thread(id);
        }
        let harness = AppState::global(cx).harness_or_unknown(&archived.record.harness_id);
        let name = project.name.clone();
        let thread = cx.new(|_| ThreadModel::restored(archived.record, name, harness));
        project.threads.insert(0, thread.clone());
        self.track(&thread, window, cx);
        self.activate(id, window, cx);
    }

    /// Asks before removing a project from Helm.
    fn confirm_remove_project(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.id == project_id)
        else {
            return;
        };
        let threads = project
            .threads
            .iter()
            .filter(|thread| !thread.read(cx).is_managed())
            .count()
            + project.archived.len();
        let swarms = self
            .swarms
            .read(cx)
            .all()
            .filter(|swarm| swarm.project == project_id)
            .count();
        let count = |n: usize, one: &str, many: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        };
        let mut lost = Vec::new();
        if threads > 0 {
            lost.push(count(threads, "thread", "threads"));
        }
        if swarms > 0 {
            lost.push(count(swarms, "swarm", "swarms"));
        }
        let mut detail = if lost.is_empty() {
            String::new()
        } else {
            format!(
                "Its {} {} deleted from Helm, and running agents stop. ",
                lost.join(" and "),
                if threads + swarms == 1 { "is" } else { "are" }
            )
        };
        detail.push_str("The folder and its files stay as they are");
        detail.push_str(if swarms > 0 {
            ", and so do swarm worktrees and branches."
        } else {
            "."
        });
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove “{}” from Helm?", project.name),
            Some(&detail),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.remove_project(project_id, window, cx)
                });
            }
        })
        .detach();
    }

    /// Takes a project out of Helm: its agents stop, and its threads and
    /// swarms are deleted. Nothing on disk changes.
    fn remove_project(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .projects
            .iter()
            .position(|project| project.id == project_id)
        else {
            return;
        };
        let project = self.projects.remove(index);
        let ids: Vec<ThreadId> = project
            .threads
            .iter()
            .map(|thread| thread.read(cx).id)
            .collect();
        // Deleted first, so nothing a stopping agent says saves them again.
        for thread in &project.threads {
            thread.update(cx, |thread, cx| thread.delete(cx));
        }
        for id in &ids {
            self.swarms.read(cx).forget(*id);
        }
        self.boards
            .update(cx, |boards, cx| boards.forget(project_id, cx));
        self.board_views.remove(&project_id);
        self.page = self.page.filter(|page| *page != Page::Board(project_id));
        let swarms: Vec<SwarmId> = self
            .swarms
            .read(cx)
            .all()
            .filter(|swarm| swarm.project == project_id)
            .map(|swarm| swarm.id)
            .collect();
        self.swarms.update(cx, |coordinator, cx| {
            for swarm in swarms {
                coordinator.archive(swarm, cx);
            }
        });
        if let Some(store) = AppState::global(cx).store() {
            store.delete_project(project_id);
        }
        for id in &ids {
            self.views.remove(id);
        }
        if self.active.is_some_and(|active| ids.contains(&active)) {
            self.active = None;
            if let Some(next) = self.ordered_threads(cx).first().copied() {
                self.activate(next, window, cx);
            }
        }
        self.forget_unused_folders(cx);
        self.sync_badge(cx);
        cx.notify();
    }

    /// Forgets a thread's view; if it was showing, shows the one that took
    /// its place in the sidebar.
    fn drop_view(
        &mut self,
        id: ThreadId,
        position: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.views.remove(&id);
        self.swarms.read(cx).forget(id);
        if self.active == Some(id) {
            self.active = None;
            let remaining = self.ordered_threads(cx);
            if let Some(next) = position
                .and_then(|position| remaining.get(position.min(remaining.len().saturating_sub(1))))
                .copied()
            {
                self.activate(next, window, cx);
            }
        }
        self.forget_unused_folders(cx);
        self.sync_badge(cx);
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
        // Comma-separated, opened in order: the last one shows.
        for tab in tab.iter().flat_map(|tabs| tabs.split(',')) {
            match tab.trim() {
                "files" => self.open_tab(RailTab::Files, cx),
                "arch" => self.open_tab(RailTab::Arch, cx),
                "arch-full" => {
                    self.open_tab(RailTab::Arch, cx);
                    self.arch_full = true;
                }
                "thread" => self.open_tab(RailTab::Thread, cx),
                "agents" => self.open_tab(RailTab::Agents, cx),
                "tasks" => self.open_tab(RailTab::Tasks, cx),
                "terminal" => self.add_terminal(cx),
                "simulator" => self.open_tab(RailTab::Simulator, cx),
                "waiting" => self.open_waiting(cx),
                _ => self.open_tab(RailTab::Changes, cx),
            }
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

    /// One 44 px toolbar across the window. Its left part continues the
    /// sidebar (traffic lights and the sidebar toggle); the rest names the
    /// thread and holds its status, branch and the side-panel toggle.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let traffic_lights = if cfg!(target_os = "macos") {
            px(80.)
        } else {
            px(12.)
        };
        let chevron = || {
            icon(IconName::ChevronRight)
                .with_size(px(14.))
                .text_color(palette::subtle().opacity(0.7))
        };
        let board = self.shown_board().and_then(|shown| {
            let project = self.projects.iter().find(|project| project.id == shown)?;
            Some(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .text_sm()
                    .child(
                        div()
                            .text_color(palette::subtle())
                            .child(project.name.clone()),
                    )
                    .child(chevron())
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child("Board"),
                    ),
            )
        });
        let board = board.or_else(|| {
            (self.page == Some(Page::Cto)).then(|| {
                h_flex().text_sm().child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text())
                        .child("Delegate"),
                )
            })
        });
        // A page is about no thread.
        let thread = self
            .active_thread(cx)
            .filter(|_| self.page.is_none())
            .map(|thread| thread.read(cx));
        let breadcrumb = thread.map(|thread| {
            let swarm_title = match (&thread.membership, thread.issue) {
                (Some(membership), _) => self
                    .swarms
                    .read(cx)
                    .get(membership.swarm)
                    .map(|swarm| swarm.title.clone()),
                (None, Some(_)) => Some("Board".into()),
                (None, None) => None,
            };
            h_flex()
                .min_w_0()
                .gap_1p5()
                .text_sm()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(palette::subtle())
                        .child(thread.project_name.clone()),
                )
                .child(chevron())
                .when_some(swarm_title, |crumbs, title| {
                    crumbs
                        .child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .truncate()
                                .text_color(palette::subtle())
                                .child(title),
                        )
                        .child(chevron())
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text())
                        .child(thread.display_title()),
                )
        });

        // A word for states that need the human; quiet otherwise. The
        // thread itself shows when its agent is at work.
        let status = thread.and_then(|thread| {
            let look =
                items::thread_status_look(&thread.status, false).filter(|look| !look.spinner)?;
            Some(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .text_xs()
                    .text_color(look.color)
                    .child(icon(look.icon).with_size(px(14.)).text_color(look.color))
                    .child(look.word),
            )
        });
        let swarm_agent = thread.and_then(|thread| {
            let membership = thread.membership.as_ref()?;
            let swarms = self.swarms.read(cx);
            let swarm = swarms.get(membership.swarm)?;
            let branch = swarm
                .agent(&membership.handle)
                .and_then(|agent| agent.branch.clone());
            Some((swarms.is_attached(thread.id), branch))
        });
        let branch = match &swarm_agent {
            Some((_, branch)) => branch.clone(),
            None => thread.and_then(|thread| {
                self.folders
                    .get(&thread.root)
                    .and_then(|folder| folder.branch.clone())
            }),
        };

        let left = h_flex()
            .h_full()
            .flex_shrink_0()
            .pl(traffic_lights)
            .pr_2()
            .gap_1()
            .justify_end()
            .when(self.sidebar_open, |left| {
                left.w(px(SIDEBAR_WIDTH))
                    .bg(palette::panel())
                    .border_r_1()
                    .border_color(palette::hairline())
            })
            .when(!self.sidebar_open, |left| {
                left.border_b_1()
                    .border_color(palette::hairline().opacity(0.75))
                    .child(
                        Button::new("new-thread")
                            .icon(Icon::new(IconName::SquarePen))
                            .ghost()
                            .tooltip("New thread (⌘N)")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.new_thread(&NewThread, window, cx)
                            })),
                    )
            })
            .child(
                Button::new("toggle-sidebar")
                    .icon(Icon::new(IconName::PanelLeft))
                    .ghost()
                    .tooltip(if self.sidebar_open {
                        "Hide sidebar (⌘B)"
                    } else {
                        "Show sidebar (⌘B)"
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sidebar_open = !this.sidebar_open;
                        cx.notify();
                    })),
            );

        let right = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_5()
            .pr_3()
            .gap_3()
            .border_b_1()
            .border_color(palette::hairline().opacity(0.75))
            .children(board)
            .children(breadcrumb)
            .child(div().flex_1())
            .children(status)
            .when_some(swarm_agent, |bar, (attached, _)| {
                bar.child(mcp_chip(attached))
            })
            .when_some(branch, |bar, branch| {
                bar.child(
                    h_flex()
                        .id("branch")
                        .flex_shrink_0()
                        .max_w(px(260.))
                        .h(px(24.))
                        .px_2()
                        .gap_1p5()
                        .rounded(px(6.))
                        .bg(palette::panel_raised())
                        .text_xs()
                        .text_color(palette::muted())
                        .tooltip({
                            let branch = branch.clone();
                            move |window, cx| {
                                Tooltip::new(format!("On branch {branch}")).build(window, cx)
                            }
                        })
                        .child(icon(IconName::GitBranch).with_size(px(14.)))
                        .child(div().min_w_0().truncate().child(branch)),
                )
            })
            .when_some(self.rail_tip(cx), |bar, tip| {
                bar.child(
                    div().debug_selector(|| "toggle-rail".into()).child(
                        Button::new("toggle-rail")
                            .icon(Icon::new(IconName::PanelRight))
                            .ghost()
                            .tooltip(tip)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.toggle_rail(window, cx)
                            })),
                    ),
                )
            });

        TitleBar::new()
            .h(px(44.))
            .pl(px(0.))
            .bg(palette::base())
            .border_color(gpui_kit::transparent_black())
            .child(h_flex().flex_1().h_full().child(left).child(right))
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
        let workspace = cx.entity().downgrade();
        let active = self.active_swarm(cx) == Some(id);
        let total = swarm.counts.total();
        let meta = if total == 0 {
            "Planning".to_string()
        } else {
            format!("{} of {total} tasks", swarm.counts.done)
        };
        let (state_word, state_color) = match swarm.state {
            SwarmState::Paused => (Some("Paused"), palette::attention()),
            SwarmState::Finished => (Some("Finished"), palette::success()),
            SwarmState::Running => (None, palette::subtle()),
        };
        h_flex()
            .id(SharedString::from(format!("swarm-{id}")))
            .group("swarm-row")
            .w_full()
            .pl(px(24.))
            .pr(px(10.))
            .py(px(7.))
            .gap(px(10.))
            .items_start()
            .rounded(px(8.))
            .when(active, |row| row.bg(palette::hover()))
            .hover(|style| style.bg(palette::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.collapsed_swarms.remove(&id) {
                    this.collapsed_swarms.insert(id);
                }
                cx.notify();
            }))
            .child(items::swarm_tile(20.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(palette::text())
                            .child(swarm.title.clone()),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(44.))
                                    .child(crate::swarm_view::progress_bar(&swarm.counts)),
                            )
                            .when_some(state_word, |row, word| {
                                row.child(div().flex_shrink_0().text_color(state_color).child(word))
                            })
                            .child(div().min_w_0().truncate().child(meta))
                            .when(swarm.needs_you > 0, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(palette::attention())
                                        .child(if swarm.needs_you == 1 {
                                            "1 needs you".to_string()
                                        } else {
                                            format!("{} need you", swarm.needs_you)
                                        }),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .pt(px(3.))
                    .when(!collapsed, |chevron| {
                        chevron
                            .invisible()
                            .group_hover("swarm-row", |style| style.visible())
                    })
                    .child(
                        icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .with_size(px(14.))
                        .text_color(palette::subtle()),
                    ),
            )
            .context_menu(move |menu, _, _| {
                let (archive, delete) = (workspace.clone(), workspace.clone());
                menu.item(
                    PopupMenuItem::new("Archive")
                        .icon(Icon::new(IconName::Archive))
                        .on_click(move |_, _, cx| {
                            let _ = archive.update(cx, |this, cx| {
                                this.swarms.update(cx, |swarms, cx| swarms.archive(id, cx))
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Delete…")
                        .icon(Icon::new(IconName::Trash))
                        .on_click(move |_, window, cx| {
                            let _ = delete
                                .update(cx, |this, cx| this.confirm_delete_swarm(id, window, cx));
                        }),
                )
            })
            .into_any_element()
    }

    /// Asks before deleting a swarm for good.
    fn confirm_delete_swarm(
        &mut self,
        swarm: SwarmId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self
            .swarms
            .read(cx)
            .get(swarm)
            .map(|swarm| swarm.title.clone())
        else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Delete the swarm “{title}”?"),
            Some(
                "Its agents stop, and the swarm and its agents' conversations are removed \
                 from Helm for good. Its worktrees and branches stay on disk. This can't be \
                 undone.",
            ),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    this.swarms
                        .update(cx, |swarms, cx| swarms.delete(swarm, cx))
                });
            }
        })
        .detach();
    }

    fn render_thread_row(
        &self,
        thread: &Entity<ThreadModel>,
        nested: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = thread.read(cx);
        let id = model.id;
        let active = self.active == Some(id) && self.page.is_none();
        let unread = model.unread && !active;
        let ring = if active {
            palette::selected()
        } else {
            palette::panel()
        };
        let dot = items::status_dot(&model.status, unread);
        if nested {
            // A swarm agent: its handle and what it's doing.
            let activity = model
                .membership
                .as_ref()
                .and_then(|membership| {
                    let swarms = self.swarms.read(cx);
                    let swarm = swarms.get(membership.swarm)?;
                    swarm.agent_activity(&membership.handle).or_else(|| {
                        Some(
                            swarm_agent_look(swarm, &membership.handle, Some(model))
                                .word
                                .to_string(),
                        )
                    })
                })
                .unwrap_or_default();
            let handle = model
                .membership
                .as_ref()
                .map(|membership| format!("@{}", membership.handle))
                .unwrap_or_default();
            let row = h_flex()
                .id(SharedString::from(format!("thread-{id}")))
                .w_full()
                .h(px(28.))
                .pl(px(54.))
                .pr(px(10.))
                .gap_2()
                .rounded(px(8.))
                .text_xs()
                .when(active, |el| el.bg(palette::selected()))
                .when(!active, |el| el.hover(|style| style.bg(palette::hover())))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.activate(id, window, cx)
                }))
                .child(items::agent_tile(
                    &model.harness.id,
                    &model.harness.name,
                    16.,
                    dot,
                    ring,
                ))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(palette::text())
                        .child(handle),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::muted())
                        .child(activity),
                );
            return row.into_any_element();
        }

        // A solo thread: one line when idle, a second when something's
        // happening, saying what.
        let look = items::thread_status_look(&model.status, false);
        let busy = model.status.is_busy();
        let (look, activity) = match look {
            Some(look) => (Some(look), busy.then(|| thread_activity(model)).flatten()),
            None => match items::background_look(model.background()) {
                Some((look, what)) => (Some(look), Some(what)),
                None => (None, None),
            },
        };
        let dot = dot.or_else(|| look.as_ref().map(|look| look.color));
        let second_line = look.as_ref().map(|look| {
            h_flex()
                .min_w_0()
                .gap_1()
                .text_xs()
                .text_color(palette::subtle())
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(look.color)
                        .child(look.word),
                )
                .when_some(activity, |line, activity| {
                    line.child("·")
                        .child(div().min_w_0().truncate().child(activity))
                })
        });
        let when = (look.is_none()).then(|| items::relative_time(model.last_activity.elapsed()));
        let row = h_flex()
            .id(SharedString::from(format!("thread-{id}")))
            .w_full()
            .pl(px(24.))
            .pr(px(10.))
            .py(px(7.))
            .gap(px(10.))
            .when(second_line.is_some(), |row| row.items_start())
            .when(second_line.is_none(), |row| row.items_center())
            .rounded(px(8.))
            .when(active, |el| el.bg(palette::selected()))
            .when(!active, |el| el.hover(|style| style.bg(palette::hover())))
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.activate(id, window, cx)),
            )
            .child(items::agent_tile(
                &model.harness.id,
                &model.harness.name,
                20.,
                dot,
                ring,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .when(unread, |title| title.font_weight(FontWeight::MEDIUM))
                            .text_color(if active || unread || look.is_some() {
                                palette::text()
                            } else {
                                palette::muted()
                            })
                            .child(model.display_title()),
                    )
                    .children(second_line),
            )
            .when_some(when, |row, when| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(when),
                )
            });

        let workspace = cx.entity().downgrade();
        row.context_menu(move |menu, _, _| {
            let (archive, delete) = (workspace.clone(), workspace.clone());
            menu.item(
                PopupMenuItem::new("Archive")
                    .icon(Icon::new(IconName::Archive))
                    .on_click(move |_, window, cx| {
                        let _ = archive.update(cx, |this, cx| this.archive_thread(id, window, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Delete…")
                    .icon(Icon::new(IconName::Trash))
                    .on_click(move |_, window, cx| {
                        let _ = delete.update(cx, |this, cx| this.confirm_delete(id, window, cx));
                    }),
            )
        })
        .into_any_element()
    }

    /// The "Archived · n" row that opens a project's archived threads.
    fn render_archived_toggle(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let project_id = project.id;
        h_flex()
            .id(SharedString::from(format!("archived-{project_id}")))
            .w_full()
            .pl_3()
            .pr_2()
            .py_1()
            .gap_1p5()
            .rounded_md()
            .text_xs()
            .text_color(palette::subtle())
            .hover(|style| style.bg(palette::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(project) = this.projects.iter_mut().find(|p| p.id == project_id) {
                    project.show_archived = !project.show_archived;
                }
                cx.notify();
            }))
            .child(icon(if project.show_archived {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            }))
            .child(format!("Archived · {}", project.archived.len()))
            .into_any_element()
    }

    fn render_archived_row(&self, archived: &ArchivedThread, cx: &mut Context<Self>) -> AnyElement {
        let id = archived.record.id;
        let age = Duration::from_millis((now_ms() - archived.archived_at).max(0) as u64);
        let when = match items::relative_time(age).as_str() {
            "now" => "archived just now".to_string(),
            when => format!("archived {when} ago"),
        };
        let workspace = cx.entity().downgrade();
        h_flex()
            .id(SharedString::from(format!("archived-thread-{id}")))
            .group("archived-row")
            .relative()
            .w_full()
            .pl_3()
            .pr_2()
            .py_1p5()
            .gap_2()
            .items_start()
            .rounded_md()
            .hover(|style| style.bg(palette::hover()))
            .child(
                div()
                    .pt(px(3.))
                    .child(icon(IconName::Archive).text_color(palette::subtle())),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(palette::muted())
                            .child(archived.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(format!("{} · {when}", archived.harness)),
                    ),
            )
            .child(
                // Over the text on the right, so it isn't cut short.
                h_flex()
                    .absolute()
                    .top_1()
                    .right_1()
                    .rounded_md()
                    .bg(palette::hover())
                    .invisible()
                    .group_hover("archived-row", |style| style.visible())
                    .child(
                        Button::new(SharedString::from(format!("restore-{id}")))
                            .icon(Icon::new(IconName::ArchiveRestore))
                            .ghost()
                            .small()
                            .tooltip("Restore")
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.restore_thread(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("delete-{id}")))
                            .icon(Icon::new(IconName::Trash))
                            .ghost()
                            .small()
                            .tooltip("Delete…")
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.confirm_delete(id, window, cx)
                            })),
                    ),
            )
            .context_menu(move |menu, _, _| {
                let (restore, delete) = (workspace.clone(), workspace.clone());
                menu.item(
                    PopupMenuItem::new("Restore")
                        .icon(Icon::new(IconName::ArchiveRestore))
                        .on_click(move |_, window, cx| {
                            let _ =
                                restore.update(cx, |this, cx| this.restore_thread(id, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new("Delete…")
                        .icon(Icon::new(IconName::Trash))
                        .on_click(move |_, window, cx| {
                            let _ =
                                delete.update(cx, |this, cx| this.confirm_delete(id, window, cx));
                        }),
                )
            })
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
                    .h(px(30.))
                    .px(px(10.))
                    .gap_2()
                    .rounded(px(8.))
                    .text_sm()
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
                    .child(
                        icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .with_size(px(14.))
                        .text_color(palette::subtle()),
                    )
                    .child(icon(IconName::Folder))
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
                    .context_menu({
                        let workspace = cx.entity().downgrade();
                        move |menu, _, _| {
                            let (thread, swarm, remove) =
                                (workspace.clone(), workspace.clone(), workspace.clone());
                            menu.item(
                                PopupMenuItem::new("New thread")
                                    .icon(Icon::new(IconName::Plus))
                                    .on_click(move |_, window, cx| {
                                        let _ = thread.update(cx, |this, cx| {
                                            this.new_thread_in(project_id, window, cx)
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("New swarm…")
                                    .icon(Icon::new(IconName::UsersRound))
                                    .on_click(move |_, window, cx| {
                                        let _ = swarm.update(cx, |this, cx| {
                                            this.open_swarm_sheet(project_id, window, cx)
                                        });
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Remove project…")
                                    .icon(Icon::new(IconName::Trash))
                                    .on_click(move |_, window, cx| {
                                        let _ = remove.update(cx, |this, cx| {
                                            this.confirm_remove_project(project_id, window, cx)
                                        });
                                    }),
                            )
                        }
                    })
                    .into_any_element(),
            );
            if collapsed {
                continue;
            }
            rows.push(self.render_board_row(project_id, cx));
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
                if !thread.read(cx).is_managed() {
                    rows.push(self.render_thread_row(thread, false, cx));
                }
            }
            if !project.archived.is_empty() {
                rows.push(self.render_archived_toggle(project, cx));
                if project.show_archived {
                    for archived in &project.archived {
                        rows.push(self.render_archived_row(archived, cx));
                    }
                }
            }
        }

        let waiting = self.waiting_count(cx);
        let nav_row = |id: &'static str, name: IconName, label: SharedString| {
            h_flex()
                .id(id)
                .w_full()
                .h(px(32.))
                .px(px(10.))
                .gap(px(10.))
                .rounded(px(8.))
                .text_sm()
                .text_color(palette::muted())
                .hover(|style| style.bg(palette::hover()).text_color(palette::text()))
                .cursor_pointer()
                .child(icon(name))
                .child(div().flex_1().min_w_0().truncate().child(label))
        };
        // Records that don't go together, for the human to say which holds.
        let to_settle = self.cto.read(cx).known().conflicts().len();
        let shortcut =
            |keys: &'static str| div().text_xs().text_color(palette::subtle()).child(keys);
        let nav = v_flex()
            .px_2()
            .pt_1()
            .pb_3()
            .gap(px(1.))
            .child(
                nav_row("nav-new-thread", IconName::SquarePen, "New thread".into())
                    .text_color(palette::text())
                    .child(shortcut("⌘N"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.new_thread(&NewThread, window, cx)
                    })),
            )
            .child(
                nav_row("nav-search", IconName::Search, "Search".into())
                    .child(shortcut("⌘K"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_palette(&OpenPalette, window, cx)
                    })),
            )
            .child(
                nav_row("nav-waiting", IconName::Inbox, "Waiting on you".into())
                    .when(waiting > 0, |row| {
                        row.child(
                            div()
                                .min_w(px(18.))
                                .h(px(18.))
                                .px(px(5.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(palette::attention().opacity(0.18))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::attention())
                                .child(waiting.to_string()),
                        )
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_waiting(cx))),
            )
            .child(
                nav_row("nav-cto", IconName::Compass, "Delegate".into())
                    .when(
                        self.page == Some(Page::Cto) && self.settings.is_none(),
                        |row| row.bg(palette::selected()).text_color(palette::text()),
                    )
                    .when(
                        self.cto.read(cx).is_working() || self.cto.read(cx).is_deciding(),
                        |row| row.child(div().size(px(7.)).rounded_full().bg(palette::running())),
                    )
                    .when(to_settle > 0, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::attention())
                                .child(to_settle.to_string()),
                        )
                    })
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.open_cto(window, cx)),
                    ),
            );
        let projects_label = h_flex()
            .px(px(10.))
            .pt_1()
            .pb_1()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::subtle())
                    .child("PROJECTS"),
            )
            .child(
                Button::new("open-project")
                    .icon(Icon::new(IconName::Plus))
                    .ghost()
                    .xsmall()
                    .tooltip("Open project (⌘O)")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_project(&OpenProject, window, cx)
                    })),
            );
        let phones = crate::remote::remote(cx)
            .map(|remote| remote.read(cx).connected())
            .unwrap_or_default();
        let footer = v_flex()
            .p_2()
            .border_t_1()
            .border_color(palette::hairline())
            // Whoever sits here should know someone is following along.
            .when(!phones.is_empty(), |footer| {
                footer.child(
                    nav_row(
                        "nav-phones",
                        IconName::Smartphone,
                        match &phones[..] {
                            [phone] => format!("{phone} is connected").into(),
                            phones => format!("{} phones are connected", phones.len()).into(),
                        },
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.show_remote_settings(window, cx),
                    )),
                )
            })
            .child(
                nav_row(
                    "nav-settings",
                    IconName::Settings2,
                    "Agents and settings".into(),
                )
                .child(shortcut("⌘,"))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.toggle_settings(&OpenSettings, window, cx)
                })),
            );

        v_flex()
            .h_full()
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .bg(palette::panel())
            .border_r_1()
            .border_color(palette::hairline())
            .child(nav)
            .child(
                v_flex()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_3()
                    .gap(px(1.))
                    .child(projects_label)
                    .children(rows),
            )
            .child(footer)
            .into_any_element()
    }

    fn render_ask(&self, ask: PendingAsk, cx: &mut Context<Self>) -> AnyElement {
        let request_id = ask.request.request_id;
        let thread_id = ask.thread_id;
        let model = ask.thread.read(cx);
        let on_board = model.issue.is_some();
        let asked = model
            .ask_note(request_id)
            .map(|(note, rules)| (note.to_string(), rules.to_vec()));
        let (note, rules) = asked.map_or((None, Vec::new()), |(note, rules)| (Some(note), rules));
        let always = allow_rule_button(&ask.thread, &ask.request, rules, cx);
        let buttons: Vec<AnyElement> = ask
            .request
            .options
            .iter()
            // On a board, what's always allowed is up to its own list.
            .filter(|option| !(on_board && option.kind == PermissionKind::AllowAlways))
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
            .children(note.map(|note| div().text_xs().text_color(palette::subtle()).child(note)))
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .children(buttons)
                    .children(always),
            )
            .into_any_element()
    }

    /// Threads whose agent is waiting for the human to sign in.
    fn pending_sign_ins(&self, cx: &App) -> Vec<Entity<ThreadModel>> {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .filter(|thread| thread.read(cx).needs_sign_in())
            .cloned()
            .collect()
    }

    /// Everything waiting for the human, in the order it's shown.
    fn waiting(&self, cx: &App) -> Vec<Waiting> {
        let swarms = self.swarms.read(cx);
        let paused =
            swarms
                .paused()
                .into_iter()
                .map(|(swarm, title, reason)| Waiting::PausedSwarm {
                    swarm,
                    title,
                    reason,
                });
        let sign_ins = self.pending_sign_ins(cx).into_iter().map(Waiting::SignIn);
        let asks = self.pending_asks(cx).into_iter().map(Waiting::Ask);
        let merges = swarms
            .merge_requests()
            .into_iter()
            .map(|(swarm, request)| Waiting::Merge(swarm, request));
        let inbox = swarms
            .human_inbox()
            .into_iter()
            .map(|(swarm, message)| Waiting::Message(swarm, message));
        let issues = self.waiting_issues(cx).into_iter().map(Waiting::Issue);
        paused
            .chain(sign_ins)
            .chain(asks)
            .chain(issues)
            .chain(merges)
            .chain(inbox)
            .collect()
    }

    fn waiting_count(&self, cx: &App) -> usize {
        self.waiting(cx).len()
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
        let started = swarms.merge_started(swarm, &request.handle);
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
                                        swarms.approve_merge(swarm, &handle, None, cx)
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
                                    this.activate(thread, window, cx);
                                    this.open_tab(RailTab::Changes, cx);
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
                        .disabled(started)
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
                        div().flex_1().min_w_0().child(
                            TextView::markdown(
                                SharedString::from(format!("inbox-{swarm}-{seq}")),
                                message.body.clone(),
                            )
                            .max_lines(6),
                        ),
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
        let options = model.sign_in_options(cx);
        let mut buttons: Vec<AnyElement> = options
            .agent
            .iter()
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
        for method in options.terminal {
            let thread = thread.clone();
            buttons.push(
                Button::new(SharedString::from(format!(
                    "rail-sign-in-terminal-{thread_id}-{}",
                    method.id
                )))
                .label(method.name.clone())
                .icon(Icon::new(IconName::Terminal))
                .outline()
                .small()
                .on_click(move |_, _, cx| {
                    let method = method.clone();
                    thread.update(cx, |thread, cx| thread.open_login(Some(method), cx))
                })
                .into_any_element(),
            );
        }
        if let Some(command) = options.login {
            let thread = thread.clone();
            buttons.push(
                Button::new(SharedString::from(format!("rail-login-{thread_id}")))
                    .label(login_label(&command))
                    .icon(Icon::new(IconName::Terminal))
                    .outline()
                    .small()
                    .on_click(move |_, _, cx| {
                        thread.update(cx, |thread, cx| thread.open_login(None, cx))
                    })
                    .into_any_element(),
            );
        }
        buttons.push(
            Button::new(SharedString::from(format!("rail-sign-in-open-{thread_id}")))
                .label("Open")
                .ghost()
                .small()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.activate(thread_id, window, cx)
                }))
                .into_any_element(),
        );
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

    /// What the workspace keeps for `root`, made on first use. Its rail
    /// starts on the swarm's agents and board when the active thread is in
    /// a swarm, else on its changes.
    fn folder(&mut self, root: &Path, cx: &App) -> &mut Folder {
        let in_swarm = self.active_swarm(cx).is_some();
        self.folders
            .entry(root.to_path_buf())
            .or_insert_with(|| Folder {
                tabs: if in_swarm {
                    vec![
                        RailTab::Agents,
                        RailTab::Tasks,
                        RailTab::Changes,
                        RailTab::Arch,
                    ]
                } else {
                    vec![RailTab::Changes, RailTab::Arch]
                },
                ..Folder::default()
            })
    }

    /// Whether a tab applies to the active thread: the swarm's agents and
    /// board only to swarm threads.
    fn tab_applies(&self, tab: &RailTab, cx: &App) -> bool {
        match tab {
            RailTab::Agents | RailTab::Tasks => self.active_swarm(cx).is_some(),
            _ => true,
        }
    }

    /// Shows or hides what's on the right: the rail, or on a board what's
    /// beside its columns. Another page has nothing there, and leaves the rail
    /// as the threads had it.
    fn toggle_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.is_none() {
            self.rail_open = !self.rail_open;
        } else if let Some(board) = self.board_in_view().cloned() {
            board.update(cx, |board, cx| board.toggle_side(window, cx));
        }
        cx.notify();
    }

    /// What the button for that says, where there's something for it to do.
    fn rail_tip(&self, cx: &App) -> Option<&'static str> {
        if self.page.is_none() {
            return Some("Changes, files and swarm (⌥⌘B)");
        }
        let shown = self.board_in_view()?.read(cx).shown_side().is_some();
        Some(if shown {
            "Hide the panel (⌥⌘B)"
        } else {
            "Show the panel (⌥⌘B)"
        })
    }

    /// The tab the rail shows.
    fn rail_selection(&self, cx: &App) -> Option<RailSelection> {
        if self.waiting_tab && self.waiting_selected {
            return Some(RailSelection::Waiting);
        }
        let folder = self
            .current_root(cx)
            .and_then(|root| self.folders.get(&root))
            .and_then(|folder| {
                folder
                    .tabs
                    .get(folder.active)
                    .filter(|tab| self.tab_applies(tab, cx))
                    .or_else(|| folder.tabs.iter().find(|tab| self.tab_applies(tab, cx)))
            });
        match folder {
            Some(tab) => Some(RailSelection::Tab(tab.clone())),
            None => self.waiting_tab.then_some(RailSelection::Waiting),
        }
    }

    /// Opens `tab` in the active folder's rail, or shows it if it's open.
    fn open_tab(&mut self, tab: RailTab, cx: &mut Context<Self>) {
        if let Some(root) = self.current_root(cx) {
            self.open_tab_in(root, tab, cx);
        }
    }

    /// Opens `tab` in `root`'s rail, or shows it if it's open.
    fn open_tab_in(&mut self, root: PathBuf, tab: RailTab, cx: &mut Context<Self>) {
        let folder = self.folder(&root, cx);
        folder.active = match folder.tabs.iter().position(|open| open.same(&tab)) {
            Some(index) => index,
            None => {
                folder.tabs.push(tab);
                folder.tabs.len() - 1
            }
        };
        self.waiting_selected = false;
        self.rail_open = true;
        self.page = None;
        self.tab_shown(&root, cx);
        cx.notify();
    }

    /// A tab coming into view catches up: Changes and Arch look at the folder
    /// again.
    fn tab_shown(&mut self, root: &Path, cx: &mut Context<Self>) {
        if let Some(folder) = self.folders.get(root)
            && matches!(folder.tabs.get(folder.active), Some(RailTab::Arch))
        {
            architecture(cx).update(cx, |arch, cx| arch.refresh(root, cx));
        }
        if let Some(folder) = self.folders.get(root)
            && matches!(folder.tabs.get(folder.active), Some(RailTab::Changes))
            && let Some(panel) = &folder.changes
        {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
    }

    fn select_tab(
        &mut self,
        root: PathBuf,
        tab: &RailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(folder) = self.folders.get_mut(&root)
            && let Some(index) = folder.tabs.iter().position(|open| open.same(tab))
        {
            folder.active = index;
        }
        self.waiting_selected = false;
        self.tab_shown(&root, cx);
        self.focus_active_terminal(window, cx);
        cx.notify();
    }

    fn close_tab(&mut self, root: PathBuf, tab: &RailTab, cx: &mut Context<Self>) {
        if let Some(folder) = self.folders.get_mut(&root)
            && let Some(index) = folder.tabs.iter().position(|open| open.same(tab))
        {
            // A terminal's shell ends with its tab.
            folder.tabs.remove(index);
            if folder.active > index {
                folder.active -= 1;
            }
            folder.active = folder.active.min(folder.tabs.len().saturating_sub(1));
        }
        cx.notify();
    }

    /// A new shell in the active folder, in a tab of its own.
    fn add_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.current_root(cx) else {
            return;
        };
        let view = cx.new(|cx| TerminalView::new(root.clone(), cx));
        self.show_terminal(root, view, cx);
    }

    /// Shows a new terminal in `root`'s rail.
    fn show_terminal(&mut self, root: PathBuf, view: Entity<TerminalView>, cx: &mut Context<Self>) {
        let folder = self.folder(&root, cx);
        folder.terminals += 1;
        let number = folder.terminals;
        self.open_tab_in(root, RailTab::Terminal { number, view }, cx);
    }

    /// Runs a command from a thread in a terminal in its folder, and shows
    /// that with the keyboard in it. Terminals the human opened are left
    /// alone, and so is one that's busy or has something typed in it: the
    /// command gets a new one then.
    fn run_command(
        &mut self,
        root: PathBuf,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let idle = self
            .folder(&root, cx)
            .tabs
            .iter()
            .rev()
            .find_map(|tab| match tab {
                RailTab::Terminal { number, view } if view.read(cx).takes_commands() => {
                    Some((*number, view.clone()))
                }
                _ => None,
            });
        let view = match idle {
            Some((number, view)) => {
                let shown = view.clone();
                self.open_tab_in(root, RailTab::Terminal { number, view }, cx);
                shown
            }
            None => {
                let view = cx.new(|cx| TerminalView::for_commands(root.clone(), cx));
                self.show_terminal(root, view.clone(), cx);
                view
            }
        };
        view.update(cx, |view, cx| view.run(command, cx));
        self.focus_active_terminal(window, cx);
    }

    /// A new terminal tab, with the keyboard in it.
    fn open_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_terminal(cx);
        self.focus_active_terminal(window, cx);
    }

    /// Puts the keyboard in the shown tab when it's a terminal.
    fn focus_active_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(RailSelection::Tab(RailTab::Terminal { view, .. })) = self.rail_selection(cx) {
            let focus = view.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
    }

    fn open_waiting(&mut self, cx: &mut Context<Self>) {
        self.waiting_tab = true;
        self.waiting_selected = true;
        self.rail_open = true;
        self.page = None;
        cx.notify();
    }

    fn close_waiting(&mut self, cx: &mut Context<Self>) {
        self.waiting_tab = false;
        self.waiting_selected = false;
        cx.notify();
    }

    /// The palette, already searching files.
    fn open_file_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_search_at("", window, cx);
    }

    /// The palette, already searching files for `query`.
    fn open_file_search_at(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            self.open_palette(window, cx);
        }
        if let Some(palette) = &self.palette {
            let query = format!("/{query}");
            palette.update(cx, |palette, cx| palette.type_query(query, window, cx));
        }
    }

    /// The view for the tab the rail shows, made when first needed.
    fn rail_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        let root = self.current_root(cx)?;
        let RailSelection::Tab(tab) = self.rail_selection(cx)? else {
            return None;
        };
        match tab {
            RailTab::Agents | RailTab::Tasks => {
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
                let shown = if matches!(tab, RailTab::Tasks) {
                    SwarmTab::Tasks
                } else {
                    SwarmTab::Agents
                };
                // A kept panel redraws only when told to.
                panel.update(cx, |panel, cx| {
                    if panel.tab != shown {
                        panel.tab = shown;
                        cx.notify();
                    }
                });
                Some(panel.into())
            }
            RailTab::Changes => {
                let folder = self.folder(&root, cx);
                let panel = folder
                    .changes
                    .get_or_insert_with(|| cx.new(|cx| ChangesPanel::new(root.clone(), window, cx)))
                    .clone();
                Some(panel.into())
            }
            RailTab::Files => {
                if let Some(panel) = &self.folder(&root, cx).files {
                    return Some(panel.clone().into());
                }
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
                self.folder(&root, cx).files = Some(panel.clone());
                Some(panel.into())
            }
            RailTab::Arch => {
                let panel = match &self.folder(&root, cx).arch {
                    Some(panel) => panel.clone(),
                    None => self.arch_panel(&root, window, cx),
                };
                let threads: HashSet<ThreadId> = self
                    .projects
                    .iter()
                    .flat_map(|project| &project.threads)
                    .map(|thread| thread.read(cx).id)
                    .collect();
                let full = self.arch_full;
                panel.update(cx, |panel, cx| {
                    panel.set_threads(threads, cx);
                    panel.set_full(full, cx);
                });
                Some(panel.into())
            }
            RailTab::Thread => None,
            RailTab::File { view, .. } => Some(view.into()),
            RailTab::Terminal { view, .. } => Some(view.into()),
            RailTab::Simulator => Some(simulator::view(cx).into()),
        }
    }

    /// The Arch tab's panel for a folder.
    fn arch_panel(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ArchPanel> {
        let own = self.projects.iter().any(|project| project.root == root);
        let folder = root.to_path_buf();
        let panel = cx.new(|cx| ArchPanel::new(folder.clone(), own, cx));
        self._subscriptions.push(cx.subscribe_in(
            &panel,
            window,
            move |this, _, event: &ArchEvent, window, cx| match event {
                ArchEvent::Map => this.map_repository(folder.clone(), window, cx),
                ArchEvent::OpenFile(path) => {
                    this.open_preview(folder.clone(), path.clone(), None, cx)
                }
                ArchEvent::OpenFolder(path) => {
                    this.open_file_search_at(&format!("{path}/"), window, cx)
                }
                ArchEvent::OpenThread(thread) => this.activate(*thread, window, cx),
                ArchEvent::Write { thread, text } => {
                    if let Some(thread) = thread {
                        this.activate(*thread, window, cx);
                    }
                    this.arch_full = false;
                    if let Some(view) = this.active.and_then(|id| this.views.get(&id)) {
                        view.update(cx, |view, cx| view.add_to_draft(text, window, cx));
                    }
                    cx.notify();
                }
                ArchEvent::Full(full) => this.set_arch_full(*full, window, cx),
            },
        ));
        self.folder(root, cx).arch = Some(panel.clone());
        panel
    }

    /// Gives the Arch tab the whole window, or puts it back in the rail.
    fn set_arch_full(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.arch_full = full;
        if full {
            self.open_tab(RailTab::Arch, cx);
            // The message box is out of sight, so Esc comes here.
            self.focus_handle.focus(window, cx);
        } else if let Some(view) = self.active.and_then(|id| self.views.get(&id)) {
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
        cx.notify();
    }

    /// Whether the Arch tab has the window to itself. Something else opening
    /// (a file from the map, say) ends that.
    fn shows_arch_full(&mut self, cx: &App) -> bool {
        self.arch_full &= self.rail_open
            && self.settings.is_none()
            && matches!(
                self.rail_selection(cx),
                Some(RailSelection::Tab(RailTab::Arch))
            );
        self.arch_full
    }

    /// Starts tracking a project's architecture, and a thread that maps it,
    /// on what the open thread runs on.
    fn map_repository(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let like = self
            .active_thread(cx)
            .map(|thread| thread.read(cx).runs_on());
        let start = architecture(cx).update(cx, |arch, cx| arch.start(&root, cx));
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = start.await {
                tracing::error!(%error, "could not start an architecture map");
                let answer = this.update_in(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        "Helm couldn't start the map",
                        Some(&format!("Making .helm/arch failed: {error}")),
                        &["OK"],
                        cx,
                    )
                });
                if let Ok(answer) = answer {
                    let _ = answer.await;
                }
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(project) = this
                    .projects
                    .iter()
                    .find(|project| project.root == root)
                    .map(|project| project.id)
                else {
                    return;
                };
                this.new_thread_in(project, window, cx);
                if let Some(thread) = this.active_thread(cx) {
                    thread.update(cx, |thread, cx| {
                        if let Some(like) = like {
                            thread.run_like(like, cx);
                        }
                        thread.send_prompt(helm_core::arch::MAP_PROMPT.into(), cx)
                    });
                }
            });
        })
        .detach();
    }

    /// Shows a file of the project in a rail tab of its own.
    fn open_preview(
        &mut self,
        root: PathBuf,
        path: String,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let (folder, file) = (root.clone(), path.clone());
        self.open_file_tab(root, path, line, cx, |cx| {
            FilePreview::new(folder, file, line, cx)
        });
    }

    /// Shows the file a link in a thread goes to, in or outside its project.
    fn open_found(&mut self, root: PathBuf, found: Found, cx: &mut Context<Self>) {
        let Found { path, line } = found;
        match file_links::inside(&root, &path) {
            Some(path) => self.open_preview(root, path, line, cx),
            None => self.open_file_tab(root, path.display().to_string(), line, cx, |cx| {
                FilePreview::outside(path, line, cx)
            }),
        }
    }

    /// Opens the tab for the file `path`; one already open is shown again,
    /// at `line` when one is given.
    fn open_file_tab(
        &mut self,
        root: PathBuf,
        path: String,
        line: Option<u32>,
        cx: &mut Context<Self>,
        read: impl FnOnce(&mut Context<FilePreview>) -> FilePreview,
    ) {
        let open = self
            .folder(&root, cx)
            .tabs
            .iter()
            .position(|tab| matches!(tab, RailTab::File { path: shown, .. } if *shown == path));
        // Already open as the file is now, and no line to go to: just show it.
        let shown = open
            .filter(|_| line.is_none())
            .map(|index| self.folder(&root, cx).tabs[index].clone())
            .filter(|tab| matches!(tab, RailTab::File { view, .. } if view.read(cx).is_current()));
        let tab = match shown {
            Some(tab) => tab,
            None => {
                let view = cx.new(read);
                let tab = RailTab::File { path, view };
                if let Some(index) = open {
                    self.folder(&root, cx).tabs[index] = tab.clone();
                }
                tab
            }
        };
        self.open_tab_in(root, tab, cx);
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
                PaletteAction::About => crate::about::open(cx),
                PaletteAction::OpenProject => self.open_project(&OpenProject, window, cx),
                PaletteAction::ToggleSidebar => {
                    self.sidebar_open = !self.sidebar_open;
                    cx.notify();
                }
                PaletteAction::ToggleRail => self.toggle_rail(window, cx),
                PaletteAction::ShowChanges => self.open_tab(RailTab::Changes, cx),
                PaletteAction::ShowFiles => self.open_tab(RailTab::Files, cx),
                PaletteAction::ShowArch => self.open_tab(RailTab::Arch, cx),
                PaletteAction::ArchFull => self.set_arch_full(true, window, cx),
                PaletteAction::ShowBoard => self.open_active_board(None, window, cx),
                PaletteAction::ShowCto => self.open_cto(window, cx),
                PaletteAction::NewIssue => {
                    self.open_active_board(Some(Side::Write(None)), window, cx)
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
        // HELM_DEV_SWARM_MODEL and HELM_DEV_SWARM_REASONING pick every
        // agent's model and reasoning level, workers' included; without
        // them, the lead picks what workers run on.
        let pick = crate::swarm_view::AgentPick {
            harness,
            model: std::env::var("HELM_DEV_SWARM_MODEL").ok(),
            reasoning: std::env::var("HELM_DEV_SWARM_REASONING").ok(),
        };
        let fixed = pick.model.is_some() || pick.reasoning.is_some();
        self.start_swarm(
            SwarmPlan {
                project,
                kind,
                goal,
                agents: vec![pick.clone(); agents.clamp(1, crate::swarm_view::MAX_AGENTS)],
                workers: (kind == SwarmKind::Orchestrated && fixed).then_some(pick),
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
            true,
            window,
            cx,
        )
        .detach();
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

    /// Archives, restores or deletes threads (development builds only; see
    /// `HELM_DEV_THREADS` in dev.rs).
    #[cfg(feature = "dev-tools")]
    pub fn dev_thread_op(&mut self, op: &str, window: &mut Window, cx: &mut Context<Self>) {
        let newest = self
            .projects
            .iter()
            .filter_map(|project| project.archived.first())
            .max_by_key(|archived| archived.archived_at)
            .map(|archived| archived.record.id);
        match op {
            "archive" => {
                if let Some(id) = self.active {
                    self.archive_thread(id, window, cx);
                }
            }
            "show" => {
                for project in &mut self.projects {
                    project.show_archived = !project.archived.is_empty();
                }
                cx.notify();
            }
            "restore" => {
                if let Some(id) = newest {
                    self.restore_thread(id, window, cx);
                }
            }
            "delete" => {
                if let Some(id) = newest {
                    self.delete_thread(id, window, cx);
                }
            }
            "confirm" => {
                if let Some(id) = newest {
                    self.confirm_delete(id, window, cx);
                }
            }
            _ => tracing::warn!(op, "unknown HELM_DEV_THREADS op"),
        }
    }

    /// Switches the active thread's agent (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_switch_agent(&mut self, harness: &str, cx: &mut Context<Self>) {
        let harness = AppState::global(cx).harness_or_unknown(harness);
        if let Some(thread) = self.active_thread(cx) {
            thread.update(cx, |thread, cx| thread.set_harness(harness, cx));
        }
    }

    /// Sends `text` in the active thread (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_send(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(thread) = self.active_thread(cx) {
            thread.update(cx, |thread, cx| thread.send_prompt(text.to_string(), cx));
        }
    }

    /// Puts `text` in the active thread's composer (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active.and_then(|id| self.views.get(&id)).cloned() {
            view.update(cx, |view, cx| view.dev_set_draft(text, window, cx));
        }
    }

    /// Pastes `item` into the active thread's composer (development builds
    /// only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_paste(&mut self, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active.and_then(|id| self.views.get(&id)).cloned() {
            view.update(cx, |view, cx| view.dev_paste(item, window, cx));
        }
    }

    /// Removes the project with this name, without asking (development
    /// builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_remove_project(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self
            .projects
            .iter()
            .find(|project| project.name.as_ref() == name)
            .map(|project| project.id)
        {
            self.remove_project(id, window, cx);
        }
    }

    /// Signs waiting threads in by `route` (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_sign_in(&mut self, route: &str, cx: &mut Context<Self>) {
        if let Some(terminal) = self.login.clone() {
            if terminal.read(cx).dev_finished() {
                terminal.update(cx, |_, cx| cx.emit(LoginEvent::Closed));
            }
            return;
        }
        let waiting = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .find(|thread| thread.read(cx).needs_sign_in())
            .cloned();
        let Some(thread) = waiting else {
            return;
        };
        if route == "login" {
            thread.update(cx, |thread, cx| thread.open_login(None, cx));
        } else if let Some(key) = route.strip_prefix("key:")
            && let Some(variable) = thread.read(cx).sign_in_options(cx).api_key
        {
            let key = key.to_string();
            thread.update(cx, |thread, cx| thread.use_api_key(variable, key, cx));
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

    /// The rail's width, kept narrow enough to leave the thread its room.
    fn rail_width(&self, window: &Window) -> Pixels {
        let sidebar = if self.sidebar_open { SIDEBAR_WIDTH } else { 0. };
        let widest =
            (window.bounds().size.width - px(sidebar + CENTER_MIN_WIDTH)).max(px(RAIL_MIN_WIDTH));
        self.rail_width.clamp(px(RAIL_MIN_WIDTH), widest)
    }

    /// The strip on the rail's left edge that drags it wider or narrower;
    /// a double-click puts it back.
    fn render_rail_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("rail-resize")
            .group("rail-resize")
            .absolute()
            .top_0()
            .left(px(-4.))
            .h_full()
            .w(px(8.))
            .cursor_ew_resize()
            .on_drag(DraggedRail, |_, _, _, cx| cx.new(|_| DraggedRail))
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.rail_width = px(RAIL_WIDTH);
                    this.save_rail_width(cx);
                    cx.notify();
                }
            }))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(3.))
                    .h_full()
                    .w(px(2.))
                    .group_hover("rail-resize", |style| {
                        style.bg(palette::accent().opacity(0.5))
                    }),
            )
            .into_any_element()
    }

    fn save_rail_width(&self, cx: &mut Context<Self>) {
        if let Some(store) = AppState::global(cx).store() {
            store.set_setting(RAIL_WIDTH_SETTING, &f32::from(self.rail_width).to_string());
        }
    }

    fn render_rail(
        &self,
        panel: Option<AnyView>,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selection = self.rail_selection(cx);
        let strip = self.render_rail_tabs(selection.as_ref(), cx);
        let scrolling = |child: AnyElement| {
            div()
                .id("rail-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .child(child)
                .into_any_element()
        };
        let body = match selection {
            Some(RailSelection::Waiting) => scrolling(self.render_waiting(cx)),
            Some(RailSelection::Tab(RailTab::Thread)) => scrolling(self.render_thread_details(cx)),
            // Panels fill the tab and scroll themselves, so they're kept
            // while the rest of the window redraws.
            Some(RailSelection::Tab(_)) => div()
                .flex_1()
                .min_h_0()
                .children(panel.map(|panel| panel.cached(filled())))
                .into_any_element(),
            None => self.render_rail_empty(cx),
        };
        let content = v_flex()
            .size_full()
            .bg(palette::panel())
            .border_l_1()
            .border_color(palette::hairline())
            .child(strip)
            .child(body);
        div()
            .relative()
            .h_full()
            .w(width)
            .flex_shrink_0()
            .child(content)
            .child(self.render_rail_handle(cx))
            .into_any_element()
    }

    /// Everything waiting on the human, across threads and swarms.
    fn render_waiting(&self, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = self
            .waiting(cx)
            .into_iter()
            .map(|waiting| match waiting {
                Waiting::PausedSwarm {
                    swarm,
                    title,
                    reason,
                } => self.render_paused_swarm(swarm, title, reason, cx),
                Waiting::SignIn(thread) => self.render_sign_in_ask(thread, cx),
                Waiting::Ask(ask) => self.render_ask(ask, cx),
                Waiting::Merge(swarm, request) => self.render_merge_request(swarm, request, cx),
                Waiting::Message(swarm, message) => self.render_human_message(swarm, message, cx),
                Waiting::Issue(issue) => self.render_waiting_issue(issue, cx),
            })
            .collect();
        if cards.is_empty() {
            return v_flex()
                .items_center()
                .gap_2()
                .pt_10()
                .text_sm()
                .text_color(palette::subtle())
                .child(icon(IconName::ShieldCheck).text_color(palette::subtle()))
                .child("Nothing is waiting on you")
                .into_any_element();
        }
        v_flex().gap_2().children(cards).into_any_element()
    }

    /// The active thread's agent, settings, folder and usage.
    fn render_thread_details(&self, cx: &mut Context<Self>) -> AnyElement {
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
            .gap_3()
            .children(details.into_iter().map(|(label, value)| {
                v_flex()
                    .gap_0p5()
                    .child(div().text_xs().text_color(palette::subtle()).child(label))
                    .child(div().text_sm().text_color(palette::text()).child(value))
            }))
            .into_any_element()
    }

    /// The rail with every tab closed: ways to open one.
    fn render_rail_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let add = |id: &'static str, label: SharedString, name: IconName| {
            Button::new(id)
                .label(label)
                .icon(Icon::new(name))
                .outline()
                .small()
        };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .text_center()
            .child(
                div()
                    .text_sm()
                    .text_color(palette::subtle())
                    .child("Open a tab"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_center()
                    .child(
                        add(
                            "rail-empty-changes",
                            RailTab::Changes.label(),
                            RailTab::Changes.icon(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| this.open_tab(RailTab::Changes, cx),
                        )),
                    )
                    .child(
                        add(
                            "rail-empty-arch",
                            RailTab::Arch.label(),
                            RailTab::Arch.icon(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| this.open_tab(RailTab::Arch, cx),
                        )),
                    )
                    .child(
                        add(
                            "rail-empty-files",
                            RailTab::Files.label(),
                            RailTab::Files.icon(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| this.open_tab(RailTab::Files, cx),
                        )),
                    )
                    .child(
                        add(
                            "rail-empty-terminal",
                            "Terminal".into(),
                            IconName::SquareTerminal,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.open_terminal_tab(window, cx),
                        )),
                    ),
            )
            .into_any_element()
    }

    /// The row of open tabs, then the menu that adds one.
    fn render_rail_tabs(
        &self,
        selection: Option<&RailSelection>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        let mut chips: Vec<AnyElement> = Vec::new();
        if self.waiting_tab {
            let count = self.waiting_count(cx);
            let (select, close) = (this.clone(), this.clone());
            chips.push(rail_tab_chip(
                "rail-tab-waiting".into(),
                IconName::Inbox,
                "Waiting on you".into(),
                None,
                matches!(selection, Some(RailSelection::Waiting)),
                count,
                move |_, cx| select.update(cx, |this, cx| this.open_waiting(cx)),
                move |_, cx| close.update(cx, |this, cx| this.close_waiting(cx)),
            ));
        }
        if let Some(root) = self.current_root(cx)
            && let Some(folder) = self.folders.get(&root)
        {
            for (index, tab) in folder.tabs.iter().enumerate() {
                if !self.tab_applies(tab, cx) {
                    continue;
                }
                let selected =
                    matches!(selection, Some(RailSelection::Tab(shown)) if shown.same(tab));
                let tooltip = match tab {
                    RailTab::File { path, .. } => Some(SharedString::from(path.clone())),
                    _ => None,
                };
                // Decisions agents made that nobody has looked at.
                let count = match tab {
                    RailTab::Arch => architecture(cx).read(cx).unreviewed(&root),
                    _ => 0,
                };
                let (select, close) = (this.clone(), this.clone());
                let (select_root, close_root) = (root.clone(), root.clone());
                let (select_tab, close_tab) = (tab.clone(), tab.clone());
                chips.push(rail_tab_chip(
                    SharedString::from(format!("rail-tab-{index}")),
                    tab.icon(),
                    tab.label(),
                    tooltip,
                    selected,
                    count,
                    move |window, cx| {
                        select.update(cx, |this, cx| {
                            this.select_tab(select_root.clone(), &select_tab, window, cx)
                        })
                    },
                    move |_, cx| {
                        close.update(cx, |this, cx| {
                            this.close_tab(close_root.clone(), &close_tab, cx)
                        })
                    },
                ));
            }
        }

        let in_swarm = self.active_swarm(cx).is_some();
        let simulator = simulator::available(cx);
        let add_menu = Button::new("rail-add")
            .icon(Icon::new(IconName::Plus))
            .ghost()
            .small()
            .tooltip("Open a tab")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let item = |tab: RailTab| {
                    let this = this.clone();
                    let label = match tab {
                        RailTab::Thread => "Thread details".into(),
                        ref tab => tab.label(),
                    };
                    PopupMenuItem::new(label)
                        .icon(tab.icon())
                        .on_click(move |_, _, cx| {
                            let tab = tab.clone();
                            this.update(cx, |this, cx| this.open_tab(tab, cx))
                        })
                };
                if in_swarm {
                    menu = menu.item(item(RailTab::Agents)).item(item(RailTab::Tasks));
                }
                menu = menu
                    .item(item(RailTab::Changes))
                    .item(item(RailTab::Arch))
                    .item(item(RailTab::Files))
                    .item({
                        let this = this.clone();
                        PopupMenuItem::new("Terminal")
                            .icon(IconName::SquareTerminal)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| this.open_terminal_tab(window, cx))
                            })
                    })
                    .when(simulator, |menu| {
                        let this = this.clone();
                        menu.item(
                            PopupMenuItem::new("Simulator")
                                .icon(IconName::Smartphone)
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |this, cx| {
                                        this.open_tab(RailTab::Simulator, cx)
                                    })
                                }),
                        )
                    })
                    .item({
                        let this = this.clone();
                        PopupMenuItem::new("Open a file…")
                            .icon(IconName::FileText)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| this.open_file_search(window, cx))
                            })
                    });
                if !in_swarm {
                    menu = menu.item(item(RailTab::Thread));
                }
                menu.separator().item({
                    let this = this.clone();
                    PopupMenuItem::new("Waiting on you")
                        .icon(IconName::Inbox)
                        .on_click(move |_, _, cx| this.update(cx, |this, cx| this.open_waiting(cx)))
                })
            });

        h_flex()
            .h(px(38.))
            .flex_shrink_0()
            .bg(palette::base())
            .border_b_1()
            .border_color(palette::hairline())
            .child(
                h_flex()
                    .id("rail-tab-strip")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .children(chips),
            )
            .child(div().flex_shrink_0().px_1().child(add_menu))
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

impl Workspace {
    /// The sidebar, the thread and the rail, side by side.
    fn render_columns(
        &mut self,
        panel: Option<AnyView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sidebar = self.sidebar_open.then(|| self.render_sidebar(cx));
        // A page has the width to itself.
        let rail = (self.rail_open && self.page.is_none()).then(|| {
            let width = self.rail_width(window);
            self.render_rail(panel, width, cx)
        });
        // Big views are kept from frame to frame (cached): the workspace
        // redraws often (a spinner, a thread's status), and they redraw only
        // when they themselves change.
        let active_view = self.active.and_then(|id| self.views.get(&id)).cloned();
        let board = self
            .shown_board()
            .and_then(|project| self.board_views.get(&project))
            .cloned();
        let cto = self
            .cto_view
            .clone()
            .filter(|_| self.page == Some(Page::Cto));
        let page = self
            .settings
            .clone()
            .map(AnyView::from)
            .or_else(|| board.map(AnyView::from))
            .or_else(|| cto.map(AnyView::from));
        let center = match (page, active_view) {
            (Some(page), _) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(page.cached(filled()))
                .into_any_element(),
            (None, Some(view)) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(view.cached(filled()))
                .into_any_element(),
            (None, None) => self.render_welcome(cx),
        };
        h_flex()
            .flex_1()
            .min_h_0()
            // Dragging the rail's edge: it ends at the window's right.
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedRail>, window, cx| {
                    this.rail_width = event.bounds.right() - event.event.position.x;
                    this.rail_width = this.rail_width(window);
                    cx.notify();
                }),
            )
            .children(sidebar)
            .child(center)
            .children(rail)
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = self.render_title_bar(cx);
        let full = self.shows_arch_full(cx);
        let panel = self
            .rail_open
            .then(|| self.rail_panel(window, cx))
            .flatten();
        let body = if full {
            div()
                .debug_selector(|| "arch-full".into())
                .flex_1()
                .min_h_0()
                .bg(palette::panel())
                .children(panel.map(|panel| panel.cached(filled())))
        } else {
            self.render_columns(panel, window, cx)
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

        // The sign-in terminal doesn't close on a stray click: it may be
        // halfway through a login.
        let login_overlay = self.login.clone().map(|terminal| {
            div()
                .id("login-scrim")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(72.))
                .bg(palette::scrim())
                .child(terminal)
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
            .on_action(cx.listener(|this, _: &ToggleRail, window, cx| this.toggle_rail(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleBoard, window, cx| {
                if this.shown_board().is_some() {
                    this.close_page(window, cx);
                } else {
                    this.open_active_board(None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.swarm_sheet.is_some() {
                    this.close_swarm_sheet(window, cx);
                } else if this.settings.is_some() {
                    this.close_settings(window, cx);
                } else if this.arch_full {
                    this.set_arch_full(false, window, cx);
                } else if this.page.is_some() {
                    this.dismiss_page(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &StopTurn, _, cx| {
                // Not one that's out of sight.
                if this.page.is_none()
                    && let Some(thread) = this.active_thread(cx)
                {
                    thread.update(cx, |thread, cx| thread.cancel(cx));
                }
            }))
            .on_action(
                cx.listener(|this, _: &PreviousThread, window, cx| this.cycle(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextThread, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                this.arch_full = false;
                this.page = None;
                cx.notify();
                if let Some(view) = this.active.and_then(|id| this.views.get(&id)) {
                    view.update(cx, |view, cx| view.focus_composer(window, cx));
                }
            }))
            .child(title_bar)
            .child(body)
            .on_drop(cx.listener(|this, _: &DraggedRail, _, cx| this.save_rail_width(cx)))
            .on_drop(cx.listener(|_, _: &DraggedSide, _, cx| save_side_width(cx)))
            .children(sheet_overlay)
            .children(login_overlay)
            .children(palette_overlay)
    }
}

/// What the rail's edge drags. It draws nothing: the edge is the handle.
struct DraggedRail;

impl Render for DraggedRail {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The rail width saved from an earlier run, if any.
fn saved_rail_width(cx: &App) -> f32 {
    AppState::global(cx)
        .store()
        .and_then(|store| store.setting(RAIL_WIDTH_SETTING).ok().flatten())
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|width| width.is_finite())
        .unwrap_or(RAIL_WIDTH)
}

/// How a kept (cached) view is laid out: filling its slot.
fn filled() -> StyleRefinement {
    StyleRefinement::default().size_full()
}

/// What a rail tab shows.
#[derive(Clone)]
enum RailTab {
    /// The swarm's agents and board (swarm threads only).
    Agents,
    Tasks,
    /// The folder's uncommitted changes, as diffs.
    Changes,
    /// The architecture of the folder's repository.
    Arch,
    /// The folder's file tree.
    Files,
    /// The active thread's agent, settings and usage.
    Thread,
    /// One file.
    File {
        path: String,
        view: Entity<FilePreview>,
    },
    /// A shell in the folder.
    Terminal {
        number: usize,
        view: Entity<TerminalView>,
    },
    /// The iOS Simulator (one for the whole app).
    Simulator,
}

impl RailTab {
    /// Whether two tabs are the same one: there's one of each kind per
    /// folder, except files (one per file) and terminals.
    fn same(&self, other: &RailTab) -> bool {
        match (self, other) {
            (Self::File { path: a, .. }, Self::File { path: b, .. }) => a == b,
            (Self::Terminal { view: a, .. }, Self::Terminal { view: b, .. }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }

    fn label(&self) -> SharedString {
        match self {
            Self::Agents => "Agents".into(),
            Self::Tasks => "Tasks".into(),
            Self::Changes => "Changes".into(),
            Self::Arch => "Arch".into(),
            Self::Files => "Files".into(),
            Self::Thread => "Thread".into(),
            Self::File { path, .. } => path.rsplit('/').next().unwrap_or(path).to_string().into(),
            Self::Simulator => "Simulator".into(),
            Self::Terminal { number: 1, .. } => "Terminal".into(),
            Self::Terminal { number, .. } => format!("Terminal {number}").into(),
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Self::Agents => IconName::UsersRound,
            Self::Tasks => IconName::ListChecks,
            Self::Changes => IconName::GitCompare,
            Self::Arch => IconName::Network,
            Self::Files => IconName::Folder,
            Self::Thread => IconName::Info,
            Self::File { .. } => IconName::FileText,
            Self::Terminal { .. } => IconName::SquareTerminal,
            Self::Simulator => IconName::Smartphone,
        }
    }
}

/// What the workspace keeps for one folder (a project's root or a
/// worktree): its rail tabs, its Changes, Arch and Files panels once shown,
/// and the branch checked out there.
#[derive(Default)]
struct Folder {
    tabs: Vec<RailTab>,
    active: usize,
    /// Terminals opened here so far, for naming the next one.
    terminals: usize,
    changes: Option<Entity<ChangesPanel>>,
    arch: Option<Entity<ArchPanel>>,
    files: Option<Entity<FilesPanel>>,
    branch: Option<String>,
    branch_checked: Option<Instant>,
}

/// What the rail is showing.
enum RailSelection {
    Waiting,
    Tab(RailTab),
}

/// A tab in the rail's strip: icon, name, a count when there's one, and a
/// close button that shows on hover (always on the selected tab).
#[allow(clippy::too_many_arguments)]
fn rail_tab_chip(
    id: SharedString,
    name: IconName,
    label: SharedString,
    tooltip: Option<SharedString>,
    selected: bool,
    count: usize,
    on_select: impl Fn(&mut Window, &mut App) + 'static,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let group = SharedString::from(format!("{id}-group"));
    h_flex()
        .id(id.clone())
        .group(group.clone())
        .h_full()
        // Tabs give up width as more open, down to their icon and close
        // button; past that, the strip scrolls.
        .min_w(px(if selected { 124. } else { 44. }))
        .max_w(px(200.))
        .pl_2p5()
        .pr_1()
        .gap_1p5()
        .border_r_1()
        .border_color(palette::hairline())
        .text_xs()
        .cursor_pointer()
        .when(selected, |tab| {
            tab.bg(palette::panel())
                .text_color(palette::text())
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!selected, |tab| {
            tab.text_color(palette::muted())
                .hover(|style| style.text_color(palette::text()))
        })
        .tooltip({
            // Narrow tabs show only their icon; the name is always a hover away.
            let tooltip = tooltip.unwrap_or_else(|| label.clone());
            move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .on_click(move |_, window, cx| on_select(window, cx))
        .child(div().flex_shrink_0().child(Icon::new(name).size(px(14.))))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(count > 0, |tab| {
            tab.child(
                div()
                    .px(px(5.))
                    .rounded_full()
                    .bg(palette::attention().opacity(0.18))
                    .text_color(palette::attention())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(count.to_string()),
            )
        })
        .child(
            div()
                .id(SharedString::from(format!("{id}-close")))
                .size(px(18.))
                .flex_shrink_0()
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_color(palette::subtle())
                .hover(|style| style.bg(palette::hover()).text_color(palette::text()))
                .when(!selected, |close| {
                    close
                        .invisible()
                        .group_hover(group, |style| style.visible())
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_close(window, cx);
                })
                .child(Icon::new(IconName::Close).size(px(12.))),
        )
        .into_any_element()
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

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob import brings its own `test` macro.
    use super::board::open_for_tests as open;
    use super::{RailTab, ThreadViewEvent};
    use crate::app_state::folder_for_tests;
    use crate::file_links::Found;
    use gpui_kit::{EntityId, TestAppContext};

    #[gpui_kit::test]
    fn a_file_named_in_a_thread_opens_in_the_rail(cx: &mut TestAppContext) {
        let (workspace, cx) = open(cx);
        let root = workspace.read_with(cx, |this, _| this.projects[0].root.clone());
        std::fs::write(root.join("notes.md"), "- one").unwrap();
        let outside = folder_for_tests().join("out.log");
        std::fs::write(&outside, "built").unwrap();
        let thread = workspace.read_with(cx, |this, _| this.views[&this.active.unwrap()].clone());
        let mut click = |path: &std::path::Path, line: Option<u32>| {
            let path = path.to_path_buf();
            thread.update(cx, |_, cx| {
                cx.emit(ThreadViewEvent::Read(Found { path, line }));
            });
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| -> (usize, String, EntityId) {
                assert!(this.rail_open);
                let folder = &this.folders[&root];
                let files = folder.tabs.iter();
                let files = files.filter(|tab| matches!(tab, RailTab::File { .. }));
                match &folder.tabs[folder.active] {
                    RailTab::File { path, view } => (files.count(), path.clone(), view.entity_id()),
                    other => panic!("{}", other.label()),
                }
            })
        };
        let notes = root.join("notes.md");
        let first = click(&notes, None);
        assert_eq!((first.0, first.1.as_str()), (1, "notes.md"));
        assert_eq!(click(&notes, None), first, "it's shown again");
        assert_ne!(click(&notes, Some(1)).2, first.2, "at the line");

        // It changed since: what's shown is the file as it is now.
        let before = click(&notes, None);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let file = std::fs::File::options().write(true).open(&notes).unwrap();
        file.set_modified(later).unwrap();
        let after = click(&notes, None);
        assert!(after.0 == 1 && after.2 != before.2);

        // One outside the project opens too, by its whole path.
        let shown = click(&outside, None);
        assert_eq!((shown.0, shown.1), (2, outside.display().to_string()));
    }
}
