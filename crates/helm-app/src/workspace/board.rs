//! Boards in the window: the page, its row in the sidebar, what waits on the
//! human, and the folder and thread each issue gets.

use helm_core::board::{Place, Stage, Start};
use helm_core::swarm::SwarmRole;
use helm_mcp::IssueSeat;

use super::*;
use crate::board_view::{BoardView, BoardViewEvent, Side};
use crate::boards::{Boards, BoardsGlobal, IssueNews, IssueWanted};

/// A page that takes the place of the thread, and of the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Board(ProjectId),
    Cto,
}

/// An issue that needs the human.
pub(super) struct WaitingIssue {
    project: ProjectId,
    number: u32,
    title: String,
    line: String,
    stage: Stage,
}

/// Makes the boards, and follows what they need from the window.
pub(super) fn start(
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> (Entity<Boards>, Vec<Subscription>) {
    let boards = cx.new(|_| Boards::new());
    cx.set_global(BoardsGlobal(boards.clone()));
    let watch = cx.observe(&boards, |_, _, cx| cx.notify());
    let wanted = cx.subscribe_in(
        &boards,
        window,
        |this, _, event: &IssueWanted, window, cx| {
            this.make_issue_thread(
                event.project,
                event.start.clone(),
                event.place.clone(),
                window,
                cx,
            )
        },
    );
    let news = cx.subscribe_in(&boards, window, |this, _, event: &IssueNews, window, cx| {
        if let Some(thread) = this.thread(event.thread, cx) {
            this.note_attention(&thread, event.moment.clone(), window, cx);
        }
    });
    (boards, vec![watch, wanted, news])
}

impl Workspace {
    /// Shows a project's board in place of the thread.
    pub(super) fn open_board(
        &mut self,
        project: ProjectId,
        side: Option<Side>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.projects.iter().find(|found| found.id == project) else {
            return;
        };
        let root = found.root.clone();
        if !self.board_views.contains_key(&project) {
            let boards = self.boards.clone();
            let view = cx.new(|cx| BoardView::new(project, root, boards, window, cx));
            self._subscriptions.push(cx.subscribe_in(
                &view,
                window,
                |this, _, event: &BoardViewEvent, window, cx| match event {
                    BoardViewEvent::OpenThread(thread) => this.activate(*thread, window, cx),
                },
            ));
            self.board_views.insert(project, view);
        }
        self.settings = None;
        self.arch_full = false;
        self.page = Some(Page::Board(project));
        // The message box is out of sight, so Esc comes here. A form takes
        // the keyboard from there.
        self.focus_handle.focus(window, cx);
        if let Some(side) = side
            && let Some(view) = self.board_views.get(&project)
        {
            view.update(cx, |view, cx| view.show(Some(side), window, cx));
        }
        cx.notify();
    }

    /// The board of the active thread's project.
    pub(super) fn open_active_board(
        &mut self,
        side: Option<Side>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(project) = self.shown_board().or_else(|| self.active_project(cx)) {
            self.open_board(project, side, window, cx);
        }
    }

    /// Starts an issue from something said in a thread.
    pub(super) fn write_issue(
        &mut self,
        project: ProjectId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_board(project, Some(Side::Write(None)), window, cx);
        if let Some(view) = self.board_views.get(&project) {
            view.update(cx, |view, cx| view.fill_in(text, window, cx));
        }
    }

    /// Does things on the active project's board (development builds only):
    /// see `HELM_DEV_BOARD` in dev.rs.
    #[cfg(feature = "dev-tools")]
    pub fn dev_board(&mut self, op: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.shown_board().or_else(|| self.active_project(cx)) else {
            return;
        };
        let root = self
            .projects
            .iter()
            .find(|found| found.id == project)
            .map(|found| found.root.clone())
            .unwrap_or_default();
        let boards = self.boards.clone();
        boards.update(cx, |boards, cx| boards.open(project, cx));
        let mut words = op.splitn(3, ':');
        let (what, issue, rest) = (words.next(), words.next(), words.next());
        let number = issue
            .and_then(|issue| issue.trim_start_matches('T').parse().ok())
            .unwrap_or(0);
        match what.unwrap_or_default() {
            "add" => {
                let (title, detail) = (issue.unwrap_or_default(), rest.unwrap_or_default());
                let source = helm_core::board::Source::Human;
                let _ = boards.update(cx, |boards, cx| {
                    boards.add(project, title, detail, source, &[], false, None, cx)
                });
            }
            "auto" | "ask" => {
                self.boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        board.settings.auto = op == "auto";
                        ((), Vec::new())
                    })
                });
            }
            "delegate" => {
                let on = issue != Some("off");
                self.boards
                    .update(cx, |boards, cx| boards.delegate(project, on, cx));
            }
            "allow" => {
                boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        board.allow_command(issue.unwrap_or_default());
                        ((), Vec::new())
                    })
                });
            }
            // `agent:T1:codex-acp=<model>`, or `agent:T1` for any
            "agent" => {
                let pick = rest.map(|agent| {
                    let (harness, model) = agent.split_once('=').unwrap_or((agent, ""));
                    helm_core::board::AgentPick {
                        harness: harness.into(),
                        model: (!model.is_empty()).then(|| model.into()),
                        reasoning: None,
                    }
                });
                if let Some(pick) = &pick {
                    let harness = AppState::global(cx).harness_or_unknown(&pick.harness);
                    crate::app_state::learn_settings(&harness, &root, cx);
                }
                let set = boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        (board.set_agent(number, pick), Vec::new())
                    })
                });
                eprintln!("helm-dev: agent for T{number}: {set:?}");
            }
            // `after:T3:T1,T2`, or `after:T3` for nothing
            "after" => {
                let deps = rest.unwrap_or_default().split(',');
                let deps: Vec<u32> = deps
                    .filter_map(|dep| dep.trim_start_matches('T').parse().ok())
                    .collect();
                let set = boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        let set = board.set_deps(number, &deps, now_ms());
                        (set, vec![helm_core::board::BoardEffect::Fill])
                    })
                });
                eprintln!("helm-dev: T{number} waits for {deps:?}: {set:?}");
            }
            "cancel" => {
                boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| ((), board.cancel(number, now_ms())))
                });
            }
            // `seats:claude-acp,codex-acp=<model>`
            "seats" => {
                let seats = issue.unwrap_or_default().split(',').enumerate();
                let seats: Vec<helm_core::board::Seat> = seats
                    .map(|(at, seat)| {
                        let (harness, model) = seat.split_once('=').unwrap_or((seat, ""));
                        helm_core::board::Seat {
                            handle: DEFAULT_HANDLES[at].into(),
                            harness: harness.into(),
                            model: (!model.is_empty()).then(|| model.into()),
                            reasoning: None,
                        }
                    })
                    .collect();
                for seat in &seats {
                    // So that its model can be chosen.
                    let harness = AppState::global(cx).harness_or_unknown(&seat.harness);
                    crate::app_state::learn_settings(&harness, &root, cx);
                }
                boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        board.settings.seats = seats;
                        ((), Vec::new())
                    })
                });
            }
            "start" => {
                boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| ((), board.start()))
                });
            }
            "answer" => {
                let answered = boards.update(cx, |boards, cx| {
                    let question = boards.get(project)?.issue(number)?.1.open_question()?.id;
                    let choice = rest.and_then(|rest| rest.parse().ok());
                    Some(boards.answer(project, number, question, choice, "", cx))
                });
                eprintln!("helm-dev: answered T{number}: {answered:?}");
            }
            "approve" => {
                let thread = boards.read(cx).thread(project, number);
                let Some(thread) = thread else { return };
                thread.update(cx, |thread, cx| {
                    for (request, _) in thread.pending_requests() {
                        let mut options = request.options.iter();
                        let once = options.find(|option| option.kind == PermissionKind::AllowOnce);
                        eprintln!("helm-dev: approved {}", request.title);
                        thread.respond_permission(
                            request.request_id,
                            once.map(|option| option.id.clone()),
                            cx,
                        );
                    }
                });
            }
            "back" => {
                boards.update(cx, |boards, cx| {
                    boards.change(project, cx, |board| {
                        let sent = board.send_back(number, rest.unwrap_or_default(), now_ms());
                        ((), sent.unwrap_or_default())
                    })
                });
            }
            "merge" => {
                let place = boards
                    .read(cx)
                    .get(project)
                    .and_then(|board| board.issue(number)?.1.place.clone());
                let incoming = place.and_then(|place| {
                    let worktree = helm_git::Repo::discover(&place.worktree);
                    let repo = helm_git::Repo::discover(&root)?;
                    repo.incoming(&place.branch, worktree.as_ref()).ok()
                });
                if let Some(incoming) = incoming {
                    let reviewed = helm_core::swarm::WorkSnapshot {
                        base: incoming.base,
                        tree: incoming.tree,
                    };
                    boards.update(cx, |boards, cx| {
                        boards.merge(project, number, root, reviewed, cx)
                    });
                }
            }
            "show" => {
                let side = (number > 0).then_some(Side::Issue(number));
                self.open_board(project, side, window, cx);
            }
            "new" => self.open_board(project, Some(Side::Write(None)), window, cx),
            "settings" => self.open_board(project, Some(Side::Settings), window, cx),
            "import" => self.open_board(project, Some(Side::Import), window, cx),
            "stages" => {
                if let Some(board) = boards.read(cx).get(project) {
                    for number in board.work.keys() {
                        eprintln!("helm-dev: T{number} {:?}", board.stage(*number));
                    }
                }
            }
            other => eprintln!("helm-dev: no board op {other}"),
        }
    }

    pub(super) fn shown_board(&self) -> Option<ProjectId> {
        match self.page {
            Some(Page::Board(project)) => Some(project),
            _ => None,
        }
    }

    /// The board on screen; settings can be over it.
    pub(super) fn board_in_view(&self) -> Option<&Entity<BoardView>> {
        let project = self.shown_board().filter(|_| self.settings.is_none())?;
        self.board_views.get(&project)
    }

    /// Esc on a page: closes what's open in it, then the page.
    pub(super) fn dismiss_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed = match self.page {
            Some(Page::Board(project)) => self
                .board_views
                .get(&project)
                .cloned()
                .is_some_and(|view| view.update(cx, |view, cx| view.close_side(window, cx))),
            Some(Page::Cto) => self
                .cto_view
                .clone()
                .is_some_and(|view| view.update(cx, |view, cx| view.dismiss(cx))),
            None => return,
        };
        if closed {
            self.focus_handle.focus(window, cx);
        } else {
            self.close_page(window, cx);
        }
    }

    pub(super) fn close_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        if let Some(view) = self.active.and_then(|id| self.views.get(&id)) {
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
        cx.notify();
    }

    /// Makes an issue's worktree and thread, then hands them to the board.
    fn make_issue_thread(
        &mut self,
        project_id: ProjectId,
        start: Start,
        place: Option<Place>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.iter().find(|p| p.id == project_id) else {
            return;
        };
        let (name, root) = (project.name.clone(), project.root.clone());
        let number = start.issue;
        let title = self
            .boards
            .read(cx)
            .get(project_id)
            .and_then(|board| board.issue(number))
            .map(|(issue, _)| issue.title.clone())
            .unwrap_or_default();
        let folder = swarms::worktree_folder(&name, "board");
        let harness = AppState::global(cx).harness_or_unknown(&start.seat.harness);
        let task = cx.spawn_in(window, async move |this, cx| {
            let made = {
                let title = title.clone();
                cx.background_executor()
                    .spawn(async move { make_place(&root, folder, number, &title, place) })
                    .await
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let made = made.map(|place| {
                    let thread = cx.new(|_| {
                        let mut thread = ThreadModel::new(
                            project_id,
                            name.clone(),
                            place.worktree.clone(),
                            harness.clone(),
                        );
                        thread.id = start.thread;
                        thread.title = Some(format!("T{number} · {title}").into());
                        thread.issue = Some(IssueSeat {
                            project: project_id,
                            number,
                        });
                        thread
                    });
                    thread.update(cx, |thread, cx| {
                        thread.choose_model_and_reasoning(
                            start.seat.model.as_deref(),
                            start.seat.reasoning.as_deref(),
                            cx,
                        )
                    });
                    if let Some(project) = this.projects.iter_mut().find(|p| p.id == project_id) {
                        project.threads.insert(0, thread.clone());
                    }
                    this.track(&thread, window, cx);
                    (thread, place)
                });
                this.boards.update(cx, |boards, cx| {
                    boards.issue_ready(project_id, number, made, cx)
                });
                cx.notify();
            });
        });
        task.detach();
    }

    /// The board's row under its project.
    pub(super) fn render_board_row(
        &self,
        project: ProjectId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let boards = self.boards.read(cx);
        let board = boards.get(project);
        // Commands to approve wait in the issues' threads.
        let asks = self.pending_asks(cx).into_iter().filter(|ask| {
            let seat = ask.thread.read(cx).issue;
            seat.is_some_and(|seat| seat.project == project)
        });
        let waiting = board.map_or(0, |board| board.waiting_on_human().count()) + asks.count();
        let working = board.is_some_and(|board| {
            let mut numbers = board.work.keys();
            numbers.any(|number| board.stage(*number) == Some(Stage::Working))
        });
        // An issue's thread belongs to the board.
        let within = self.active_thread(cx).is_some_and(|thread| {
            thread
                .read(cx)
                .issue
                .is_some_and(|seat| seat.project == project)
        });
        let selected = match self.page {
            Some(page) => page == Page::Board(project),
            None => within && self.settings.is_none(),
        };
        h_flex()
            .id(SharedString::from(format!("board-{project}")))
            .w_full()
            .h(px(30.))
            .pl(px(32.))
            .pr(px(10.))
            .gap_2()
            .rounded(px(8.))
            .text_sm()
            .text_color(palette::muted())
            .when(selected, |row| {
                row.bg(palette::selected()).text_color(palette::text())
            })
            .hover(|style| style.bg(palette::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_board(project, None, window, cx)
            }))
            .child(icon(IconName::ListChecks).with_size(px(15.)))
            .child(div().flex_1().min_w_0().child("Board"))
            .when(working, |row| {
                row.child(div().size(px(7.)).rounded_full().bg(palette::running()))
            })
            .when(waiting > 0, |row| {
                row.child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::attention())
                        .child(waiting.to_string()),
                )
            })
            .into_any_element()
    }

    /// The issues that need the human, on every board.
    pub(super) fn waiting_issues(&self, cx: &App) -> Vec<WaitingIssue> {
        let boards = self.boards.read(cx);
        boards
            .all()
            .flat_map(|board| {
                board.waiting_on_human().filter_map(|(number, stage)| {
                    let (issue, work) = board.issue(number)?;
                    let line = match (&stage, work.asks_human()) {
                        (Stage::Stuck, _) => work.stuck.clone()?,
                        (Stage::Review, _) => "Finished, for you to look at and merge.".into(),
                        (_, question) => question?.text.clone(),
                    };
                    Some(WaitingIssue {
                        project: board.project,
                        number,
                        title: issue.title.clone(),
                        line,
                        stage,
                    })
                })
            })
            .collect()
    }

    pub(super) fn render_waiting_issue(
        &self,
        waiting: WaitingIssue,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let WaitingIssue {
            project,
            number,
            title,
            line,
            stage,
        } = waiting;
        let (name, color, label) = match stage {
            Stage::Review => (IconName::GitMerge, palette::review(), "Look at it"),
            Stage::Stuck => (IconName::TriangleAlert, palette::attention(), "Help it on"),
            _ => (IconName::MessageSquare, palette::attention(), "Answer"),
        };
        let place = self
            .projects
            .iter()
            .find(|found| found.id == project)
            .map(|found| found.name.clone())
            .unwrap_or_default();
        v_flex()
            .w_full()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(color.opacity(0.35))
            .bg(color.opacity(0.05))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(format!("T{number} · {title} · {place}")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(palette::text())
                    .child(div().pt(px(2.)).child(icon(name).text_color(color)))
                    .child(div().flex_1().min_w_0().line_clamp(4).child(line)),
            )
            .child(
                h_flex().child(
                    Button::new(SharedString::from(format!("issue-{project}-{number}")))
                        .label(label)
                        .outline()
                        .small()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_board(project, Some(Side::Issue(number)), window, cx)
                        })),
                ),
            )
            .into_any_element()
    }
}

/// The role that says how much the human hears about a thread by itself: an
/// issue's news comes from its board.
pub(super) fn role_for_news(thread: &ThreadModel) -> Option<SwarmRole> {
    match &thread.membership {
        Some(membership) => Some(membership.role),
        None => thread.issue.map(|_| SwarmRole::Worker),
    }
}

/// An issue's worktree: the one it had, or a new one from what's checked out
/// at `root`.
fn make_place(
    root: &Path,
    folder: Option<PathBuf>,
    number: u32,
    title: &str,
    before: Option<Place>,
) -> Result<Place, String> {
    if let Some(place) = before
        && helm_git::Repo::discover(&place.worktree).is_some()
    {
        return Ok(place);
    }
    let repo = helm_git::Repo::discover(root)
        .filter(helm_git::Repo::has_commits)
        .ok_or("The project's folder isn't a git repository with a commit.")?;
    let folder = folder.ok_or("Helm has no data folder to put its worktree in.")?;
    let base = repo.status().map_err(|error| error.to_string())?.branch;
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let name = match slug {
        "" => format!("t{number}"),
        slug => format!("t{number}-{slug}"),
    };
    // One of an earlier board may be in the way.
    let mut error = String::new();
    for attempt in 1..10 {
        let name = match attempt {
            1 => name.clone(),
            attempt => format!("{name}-{attempt}"),
        };
        let worktree = folder.join(&name);
        let branch = format!("helm/board/{name}");
        if worktree.exists() || repo.branch_commit(&branch).is_ok() {
            continue;
        }
        match repo.add_worktree(&worktree, &branch, None) {
            Ok(()) => {
                return Ok(Place {
                    worktree,
                    branch,
                    base,
                });
            }
            Err(problem) => {
                error = problem.to_string();
                break;
            }
        }
    }
    Err(format!("Helm couldn't make its worktree: {error}"))
}

/// A window with a workspace in it, at a project with one commit, and nothing
/// saved.
#[cfg(test)]
pub(super) fn open_for_tests(
    cx: &mut gpui_kit::TestAppContext,
) -> (Entity<Workspace>, &mut gpui_kit::VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::init(cx);
        crate::app_state::init_for_tests(cx);
        crate::actions::init(cx);
        crate::terminal::init(cx);
        crate::simulator::init(cx);
    });
    let project = crate::app_state::folder_for_tests().join("app");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "First"],
    ] {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let mut made = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let workspace = cx.new(|cx| Workspace::open(Some(project), window, cx));
        made = Some(workspace.clone());
        gpui_kit::component::Root::new(workspace, window, cx)
    });
    cx.simulate_resize(size(px(1400.), px(900.)));
    cx.run_until_parked();
    (made.unwrap(), cx)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};

    use super::{make_place, open_for_tests as open};

    #[test]
    fn an_issue_gets_a_folder_and_branch_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let (root, folder) = (dir.path().join("app"), dir.path().join("board"));
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(&root)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        let make = |title: &str, before| make_place(&root, Some(folder.clone()), 3, title, before);
        assert!(make("Fix it", None).unwrap_err().contains("git repository"));
        git(&["init", "-q", "-b", "trunk"]);
        assert!(make("Fix it", None).is_err(), "no commit to start from");
        git(&["commit", "-q", "--allow-empty", "-m", "First"]);

        let place = make("Fix the  Footer’s link!", None).unwrap();
        assert_eq!(place.branch, "helm/board/t3-fix-the-footer-s-link");
        assert_eq!(place.base.as_deref(), Some("trunk"));
        assert!(place.worktree.starts_with(&folder) && place.worktree.is_dir());
        // The one it has is used again; another by that name isn't.
        assert_eq!(make("Renamed", Some(place.clone())).unwrap(), place);
        let other = make("Fix the footer’s link", None).unwrap();
        assert_eq!(other.branch, "helm/board/t3-fix-the-footer-s-link-2");
        assert_eq!(make("修正", None).unwrap().branch, "helm/board/t3");
    }

    #[gpui_kit::test]
    fn the_rail_button_is_for_what_is_on_screen(cx: &mut TestAppContext) {
        let (workspace, cx) = open(cx);
        let press = |cx: &mut VisualTestContext| {
            let at = cx.debug_bounds("toggle-rail").unwrap().center();
            cx.simulate_click(at, Modifiers::none());
            cx.run_until_parked();
        };
        let keys = |keys: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
        };
        let rail = |cx: &mut VisualTestContext| workspace.read_with(cx, |this, _| this.rail_open);
        assert!(!rail(cx));

        // On a board it's the board's own side, and the rail stays as it was.
        workspace.update_in(cx, |this, window, cx| {
            this.open_active_board(None, window, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("board-side").is_none());
        press(cx);
        assert!(cx.debug_bounds("board-side").is_some());
        press(cx);
        assert!(cx.debug_bounds("board-side").is_none());
        // The keyboard is in the form when it goes away, and still works.
        for shown in [true, false, true, false] {
            keys("secondary-alt-b", cx);
            assert_eq!(cx.debug_bounds("board-side").is_some(), shown);
        }
        assert!(!rail(cx));

        // Another page has nothing there.
        workspace.update_in(cx, |this, window, cx| this.open_cto(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("toggle-rail").is_none());
        keys("secondary-alt-b", cx);
        assert!(!rail(cx));

        // Back in a thread it's the rail again.
        workspace.update_in(cx, |this, window, cx| this.close_page(window, cx));
        cx.run_until_parked();
        press(cx);
        assert!(rail(cx));
        keys("secondary-alt-b", cx);
        assert!(!rail(cx));
    }
}
