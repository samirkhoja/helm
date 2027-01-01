//! A project's board: its issues in columns, and beside them the one that's
//! selected, a new one, the board's settings or issues to bring in from
//! GitHub.

mod agent;
mod import;
mod issue;
mod settings;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::board::{AgentPick, Board, BoardEffect, Column, Source, Stage, Work};
use helm_core::swarm::{Task as Issue, TaskStatus, WorkSnapshot};
use helm_core::{PermissionKind, PermissionRequest, ProjectId, ThreadId};
use helm_git::FileChange;
use helm_store::now_ms;

use self::agent::Slot;
use crate::app_state::{self, AppState};
use crate::boards::{self, Boards, Tone};
use crate::cto::{Willing, cto};
use crate::items::{self, icon};
use crate::ruling_view::RulingList;
use crate::theme::palette;
use crate::thread::ThreadModel;

/// How wide what's beside the columns is until it's dragged, the narrowest it
/// goes, and how much of the page it takes at most.
const SIDE_WIDTH: f32 = 440.;
const SIDE_MIN_WIDTH: f32 = 360.;
const SIDE_SHARE: f32 = 0.75;
const SIDE_WIDTH_SETTING: &str = "layout.board_side_width";
/// The widest it's easy to read, when it has the whole page.
const READ_WIDTH: f32 = 760.;
const COLUMN_WIDTH: f32 = 220.;
/// How much of a message's first line becomes an issue's title.
const TITLE_FROM_TEXT: usize = 80;
/// The longest command a button names.
const LONGEST_RULE: usize = 32;
/// Merged issues the Done column shows; the rest are a count.
const DONE_SHOWN: usize = 20;

pub enum BoardViewEvent {
    OpenThread(ThreadId),
}

/// What's beside the columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Issue(u32),
    /// A new issue, or one being changed.
    Write(Option<u32>),
    Settings,
    Import,
}

/// The width of what's beside the columns, the same on every board.
struct SideWidth(Pixels);

impl Global for SideWidth {}

/// What the side's edge drags. It draws nothing: the edge is the handle.
pub struct DraggedSide;

impl Render for DraggedSide {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

fn side_width(cx: &App) -> Pixels {
    cx.try_global::<SideWidth>()
        .map_or(px(SIDE_WIDTH), |width| width.0)
}

/// The width saved from an earlier run, if any.
fn saved_side_width(cx: &App) -> f32 {
    AppState::global(cx)
        .setting(SIDE_WIDTH_SETTING)
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|width| width.is_finite())
        .unwrap_or(SIDE_WIDTH)
}

/// Keeps the width for the next run, once it isn't being dragged any more.
pub fn save_side_width(cx: &App) {
    let width = f32::from(side_width(cx)).to_string();
    AppState::global(cx).save_setting(SIDE_WIDTH_SETTING, &width);
}

/// A finished issue's changes, as last read.
struct Changes {
    issue: u32,
    state: Result<ReadChanges, String>,
}

struct ReadChanges {
    snapshot: WorkSnapshot,
    files: Vec<FileChange>,
    /// The diffs that are open, once read.
    open: HashMap<String, Option<String>>,
}

/// Issues to bring in from GitHub.
enum Import {
    Loading,
    Failed(String),
    Loaded(Vec<import::GitHubIssue>),
}

pub struct BoardView {
    project: ProjectId,
    root: PathBuf,
    boards: Entity<Boards>,
    side: Option<Side>,
    /// Whether that is put away for now, to come back as it was left.
    tucked: bool,
    /// The issue last looked at.
    looked_at: Option<u32>,
    /// Whether that has the page to itself, over the columns.
    side_full: bool,
    /// Where the columns are scrolled to, and each one's list.
    scroll: ScrollHandle,
    lists: Vec<ScrollHandle>,
    title: Entity<InputState>,
    detail: Entity<TextareaState>,
    later: bool,
    deps: BTreeSet<u32>,
    /// What the issue being written runs on, when it's not left to the board.
    agent: Option<AgentPick>,
    /// What the human has to say about the selected issue: an answer, what
    /// to change, or how to go on.
    say: Entity<TextareaState>,
    command: Entity<InputState>,
    /// What the CTO decided about the selected issue.
    rulings: Option<Entity<RulingList>>,
    /// Commands worth allowing, from what's in the folder.
    suggested: Vec<String>,
    /// Why the board can't run here, once that's known.
    cant_run: Option<&'static str>,
    changes: Option<Changes>,
    reading: Option<Task<()>>,
    import: Import,
    picked: HashSet<u64>,
    /// Why the last thing didn't work.
    problem: Option<String>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BoardViewEvent> for BoardView {}

impl BoardView {
    pub fn new(
        project: ProjectId,
        root: PathBuf,
        boards: Entity<Boards>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        boards.update(cx, |boards, cx| boards.open(project, cx));
        if !cx.has_global::<SideWidth>() {
            let width = saved_side_width(cx);
            cx.set_global(SideWidth(px(width)));
        }
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("What should be done?"));
        let detail = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(5, 16)
                .placeholder("What's wrong, where, and what done looks like")
        });
        let say = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8));
        let command = cx.new(|cx| InputState::new(window, cx).placeholder("cargo test"));
        let look = {
            let root = root.clone();
            cx.background_executor()
                .spawn(async move { (boards::cant_run(&root), boards::suggested_commands(&root)) })
        };
        let look = cx.spawn(async move |this, cx| {
            let (cant_run, suggested) = look.await;
            let _ = this.update(cx, |this, cx| {
                this.cant_run = cant_run;
                this.suggested = suggested;
                cx.notify();
            });
        });
        // Who's working and what waits changes with the threads, too.
        let watch = cx.observe(&boards, |this, _, cx| {
            this.follow(cx);
            cx.notify();
        });
        Self {
            project,
            root,
            boards,
            side: None,
            tucked: false,
            looked_at: None,
            side_full: false,
            scroll: ScrollHandle::new(),
            lists: Column::ALL.map(|_| ScrollHandle::new()).to_vec(),
            title,
            detail,
            later: false,
            deps: BTreeSet::new(),
            agent: None,
            say,
            command,
            rulings: cto(cx).map(|cto| cx.new(|cx| RulingList::new(cto, window, cx))),
            suggested: Vec::new(),
            cant_run: None,
            changes: None,
            reading: None,
            import: Import::Loading,
            picked: HashSet::new(),
            problem: None,
            _tasks: vec![look],
            _subscriptions: vec![watch],
        }
    }

    /// Opens something beside the columns, or closes that.
    pub fn show(&mut self, side: Option<Side>, window: &mut Window, cx: &mut Context<Self>) {
        // What was only put away comes back with what was typed in it.
        if std::mem::take(&mut self.tucked) && side.is_some() && side == self.side {
            match side {
                Some(Side::Issue(number)) => self.reveal(number, cx),
                Some(Side::Write(_)) => self.title.update(cx, |title, cx| title.focus(window, cx)),
                _ => {}
            }
            cx.notify();
            return;
        }
        self.side = side;
        self.side_full &= side.is_some();
        self.problem = None;
        self.say.update(cx, |say, cx| say.set_value("", window, cx));
        match side {
            Some(Side::Write(issue)) => self.start_writing(issue, window, cx),
            Some(Side::Import) => self.load_import(cx),
            Some(Side::Issue(number)) => {
                self.looked_at = Some(number);
                self.reveal(number, cx);
            }
            _ => {}
        }
        if let Some(rulings) = &self.rulings {
            let issue = match side {
                Some(Side::Issue(number)) => Some((self.project, number)),
                _ => None,
            };
            rulings.update(cx, |rulings, cx| rulings.show_issue(issue, cx));
        }
        self.follow(cx);
        cx.notify();
    }

    /// Scrolls to an issue's column, which a wide side could cover.
    fn reveal(&self, number: u32, cx: &App) {
        let column = self.board(cx).and_then(|board| {
            let mut columns = Column::ALL.into_iter();
            columns.position(|column| board.column(column).contains(&number))
        });
        if let Some(column) = column {
            self.scroll.scroll_to_item(column);
        }
    }

    /// What's in view beside the columns.
    pub fn shown_side(&self) -> Option<Side> {
        self.side.filter(|_| !self.tucked)
    }

    /// Puts away what's beside the columns, or brings it back as it was left.
    /// With nothing to bring back, it opens the issue that's most of use.
    pub fn toggle_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown_side().is_some() {
            self.tucked = true;
            self.side_full = false;
            cx.notify();
            return;
        }
        let side = self.side.unwrap_or_else(|| {
            self.issue_to_open(cx)
                .map_or(Side::Write(None), Side::Issue)
        });
        self.show(Some(side), window, cx);
    }

    /// The issue last looked at, while it's on the board; else one that needs
    /// the human; else the first being worked on, to do or finished.
    fn issue_to_open(&self, cx: &App) -> Option<u32> {
        let board = self.board(cx)?;
        let on_board = |number: &u32| {
            let stage = board.stage(*number);
            stage.is_some_and(|stage| stage.column().is_some())
        };
        let to_approve = |number: &u32| {
            let thread = self.boards.read(cx).thread(self.project, *number);
            thread.is_some_and(|thread| !thread.read(cx).pending_requests().is_empty())
        };
        self.looked_at
            .filter(on_board)
            .or_else(|| board.waiting_on_human().next().map(|(number, _)| number))
            .or_else(|| board.work.keys().copied().find(to_approve))
            .or_else(|| {
                let columns = [
                    Column::InProgress,
                    Column::ToDo,
                    Column::ToMerge,
                    Column::Done,
                ];
                let mut firsts = columns.into_iter().map(|column| board.column(column));
                firsts.find_map(|numbers| numbers.first().copied())
            })
    }

    /// Whether Helm has learned enough to decide anything here.
    fn can_delegate(&self, cx: &App) -> bool {
        self.boards.read(cx).willing(self.project, cx) != Willing::No
    }

    fn delegate(&mut self, on: bool, cx: &mut Context<Self>) {
        let project = self.project;
        self.boards
            .update(cx, |boards, cx| boards.delegate(project, on, cx));
        cx.notify();
    }

    /// Whether the CTO decides here.
    fn has_cto(&self, board: &Board, cx: &App) -> bool {
        board.settings.cto && self.boards.read(cx).willing(self.project, cx) == Willing::Decides
    }

    /// Puts what has the page to itself back beside the columns, or closes it
    /// there; false when nothing is open.
    pub fn close_side(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.shown_side().is_none() {
            return false;
        }
        if self.side_full {
            self.side_full = false;
            cx.notify();
        } else {
            self.show(None, window, cx);
        }
        true
    }

    fn board<'a>(&self, cx: &'a App) -> Option<&'a Board> {
        self.boards.read(cx).get(self.project)
    }

    fn start_writing(&mut self, issue: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let (title, detail, deps, agent) = issue
            .and_then(|number| self.board(cx)?.issue(number))
            .map(|(task, work)| {
                let deps = task.deps.iter().copied().collect();
                let agent = work.agent.clone();
                (task.title.clone(), task.detail.clone(), deps, agent)
            })
            .unwrap_or_default();
        self.agent = agent;
        self.later = false;
        self.deps = deps;
        self.title.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        self.detail
            .update(cx, |input, cx| input.set_value(detail, window, cx));
    }

    /// Starts a new issue with something said elsewhere: its first line is
    /// the title, and all of it the detail when there's more.
    pub fn fill_in(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim();
        let line = text.lines().next().unwrap_or_default().trim();
        let mut title: String = line.chars().take(TITLE_FROM_TEXT).collect();
        let whole = title.len() == text.len();
        if title.len() < line.len() {
            title = format!("{}…", title.trim_end());
        }
        self.later = false;
        self.deps.clear();
        self.agent = None;
        self.title
            .update(cx, |input, cx| input.set_value(title, window, cx));
        self.detail.update(cx, |input, cx| {
            input.set_value(if whole { "" } else { text }.to_string(), window, cx)
        });
        cx.notify();
    }

    fn save_written(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Side::Write(issue)) = self.side else {
            return;
        };
        let title = self.title.read(cx).value().to_string();
        let detail = self.detail.read(cx).value().to_string();
        let agent = self.agent.clone();
        let deps: Vec<u32> = self.deps.iter().copied().collect();
        let project = self.project;
        let saved = self.boards.update(cx, |boards, cx| match issue {
            Some(number) => boards
                .change(project, cx, |board| {
                    let edited = board
                        .set_deps(number, &deps, now_ms())
                        .and_then(|()| board.edit(number, &title, &detail, now_ms()))
                        .and_then(|()| board.set_agent(number, agent));
                    // It may have nothing left to wait for.
                    let then = vec![BoardEffect::Fill];
                    (edited.map_err(|error| error.to_string()), then)
                })
                .unwrap_or_else(|| Err("This board is gone.".into()))
                .map(|()| number),
            None => boards.add(
                project,
                &title,
                &detail,
                Source::Human,
                &deps,
                self.later,
                agent,
                cx,
            ),
        });
        match (saved, issue) {
            (Ok(number), Some(_)) => self.show(Some(Side::Issue(number)), window, cx),
            // Ready for the next one.
            (Ok(_), None) => self.show(Some(Side::Write(None)), window, cx),
            (Err(problem), _) => {
                self.problem = Some(problem);
                cx.notify();
            }
        }
    }

    fn render_header(&self, board: &Board, cx: &mut Context<Self>) -> AnyElement {
        let seats = board.settings.seats.len();
        let working = board
            .settings
            .seats
            .iter()
            .filter(|seat| board.issues.current_task(&seat.handle).is_some())
            .count();
        let agents = |count: usize| match count {
            1 => "1 agent".to_string(),
            count => format!("{count} agents"),
        };
        let line = match &board.paused {
            Some(why) => why.clone(),
            None if working == 0 => format!("{} waiting for an issue", agents(seats)),
            None if working == seats => format!("{} working", agents(working)),
            None => format!("{} working, {} waiting", agents(working), seats - working),
        };
        let running = board.is_running();
        let blocked = self.cant_run.is_some() || seats == 0;
        let project = self.project;
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(palette::hairline())
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text())
                    .child("Board"),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::subtle())
                    .when(running && working > 0, |row| {
                        row.child(Spinner::new().with_size(px(12.)).color(palette::running()))
                    })
                    .child(div().min_w_0().truncate().child(line)),
            )
            .when(self.can_delegate(cx), |row| {
                let on = self.has_cto(board, cx);
                let tip = if on {
                    "Questions, commands and reviews of finished work are decided for you first. You merge."
                } else {
                    "Have what agents ask decided for you, from what you chose before. You still merge."
                };
                row.child(
                    div()
                        .id("board-cto")
                        .flex_shrink_0()
                        .pr_1()
                        .child(
                            Switch::new("board-delegate")
                                .small()
                                .checked(on)
                                .label(if on { "Delegating" } else { "Delegate" })
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    this.delegate(*on, cx)
                                })),
                        )
                        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx)),
                )
            })
            .child(
                Button::new("board-new")
                    .label("New issue")
                    .icon(Icon::new(IconName::Plus))
                    .outline()
                    .small()
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.show(Some(Side::Write(None)), window, cx)
                    })),
            )
            .child(
                Button::new("board-import")
                    .label("Import")
                    .icon(Icon::new(IconName::Download))
                    .ghost()
                    .small()
                    .tooltip("Bring in issues from GitHub")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.show(Some(Side::Import), window, cx)
                    })),
            )
            .child(
                Button::new("board-settings")
                    .icon(Icon::new(IconName::Settings2))
                    .ghost()
                    .small()
                    .tooltip("Agents, commands and limits")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.show(Some(Side::Settings), window, cx)
                    })),
            )
            .child(if running {
                Button::new("board-pause")
                    .label("Pause")
                    .icon(Icon::new(IconName::Pause))
                    .outline()
                    .small()
                    .tooltip("Start nothing new. Agents at work finish their turn.")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.boards.update(cx, |boards, cx| {
                            boards.change(project, cx, |board| {
                                board.pause("Paused.");
                                ((), Vec::new())
                            })
                        });
                    }))
            } else {
                Button::new("board-start")
                    .label("Start")
                    .icon(Icon::new(IconName::Play))
                    .primary()
                    .small()
                    .disabled(blocked)
                    .tooltip("Waiting agents take the issues to do")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.boards.update(cx, |boards, cx| {
                            boards.change(project, cx, |board| ((), board.start()))
                        });
                    }))
            })
            .into_any_element()
    }

    /// What keeps the board from doing more, under its header.
    fn render_notice(&self, board: &Board, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = |text: String| {
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .px_4()
                .py_2()
                .text_xs()
                .text_color(palette::muted())
                .bg(palette::attention().opacity(0.06))
                .child(
                    icon(IconName::Info)
                        .with_size(px(13.))
                        .text_color(palette::attention()),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        if let Some(why) = self.cant_run {
            return Some(note(why.into()).into_any_element());
        }
        let ready = board.column(Column::ToDo).into_iter();
        let waits = ready
            .filter(|number| board.stage(*number) == Some(Stage::Ready))
            .count();
        if board.is_running() && waits > 0 && board.is_day_full(now_ms()) {
            return Some(
                note(format!(
                    "{} issues were started in the last day, the most this board starts.",
                    board.settings.per_day
                ))
                .into_any_element(),
            );
        }
        if board.settings.commands.is_empty() && !board.settings.auto && !board.work.is_empty() {
            return Some(
                note(if self.has_cto(board, cx) {
                    "No commands are allowed yet, so each one is judged for you. Those on the list run right away."
                        .into()
                } else {
                    "No commands are allowed yet, so agents will ask before running any.".into()
                })
                .child(
                    Button::new("board-allow")
                        .label("Choose commands")
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.show(Some(Side::Settings), window, cx)
                        })),
                )
                .child(
                    Button::new("board-use-auto")
                        .label("Use Auto")
                        .ghost()
                        .xsmall()
                        .tooltip("Agents decide which commands are safe, and ask about the rest")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.set(cx, |board| board.settings.auto = true)
                        })),
                )
                .into_any_element(),
            );
        }
        None
    }

    fn render_column(
        &self,
        board: &Board,
        column: Column,
        list: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut numbers = board.column(column);
        let count = numbers.len();
        if column == Column::Done {
            numbers.truncate(DONE_SHOWN);
        }
        let cards: Vec<AnyElement> = numbers
            .iter()
            .filter_map(|number| {
                let (issue, work) = board.issue(*number)?;
                Some(self.render_card(issue, work, board.stage(*number)?, cx))
            })
            .collect();
        let empty = match column {
            Column::ToDo => "Add an issue, and a waiting agent picks it up.",
            Column::InProgress => "Nothing is being worked on.",
            Column::ToMerge => "Finished work comes here for you to look at.",
            Column::Done => "Nothing merged yet.",
        };
        v_flex()
            .debug_selector(move || format!("board-{column:?}"))
            .flex_1()
            .min_w(px(COLUMN_WIDTH))
            .h_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .px_1()
                    .pb_2()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::muted())
                    .child(column.label())
                    .when(count > 0, |row| {
                        row.child(div().text_color(palette::subtle()).child(count.to_string()))
                    }),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("board-list-{column:?}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(list)
                    .gap_2()
                    .pb_4()
                    .when(cards.is_empty(), |list| {
                        list.child(
                            div()
                                .px_1()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child(empty),
                        )
                    })
                    .children(cards),
            )
            .into_any_element()
    }

    fn render_card(
        &self,
        issue: &Issue,
        work: &Work,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = issue.number;
        let selected = self.shown_side() == Some(Side::Issue(number));
        let look = self.look(issue, work, &stage, cx);
        // Until it starts, only what was chosen for it is known.
        let chosen = work.agent.as_ref();
        let runs_on = work.harness.as_ref().or(chosen.map(|pick| &pick.harness));
        let model = chosen.and_then(|pick| boards::model_name(pick, cx));
        let harness = runs_on.map(|id| {
            let name = AppState::global(cx).harness_name(id);
            items::agent_tile(id, &name, 18., None, palette::panel_raised())
        });
        v_flex()
            .id(("issue", number as usize))
            .debug_selector(move || format!("issue-{number}"))
            .flex_shrink_0()
            .gap_1p5()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(if selected {
                palette::accent().opacity(0.6)
            } else {
                palette::hairline()
            })
            .bg(palette::panel_raised())
            .cursor_pointer()
            .hover(|card| card.bg(palette::hover()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let side = (!selected).then_some(Side::Issue(number));
                this.show(side, window, cx)
            }))
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(div().flex_shrink_0().child(format!("T{number}")))
                    .when_some(from(&work.source), |row, from| {
                        row.child(div().flex_shrink_0().child(format!("· {from}")))
                    })
                    .child(div().flex_1())
                    .children(model.map(|model| div().min_w_0().truncate().child(model)))
                    .children(harness),
            )
            .child(
                div()
                    .text_sm()
                    .line_clamp(3)
                    .text_color(if stage == Stage::Done {
                        palette::muted()
                    } else {
                        palette::text()
                    })
                    .child(issue.title.clone()),
            )
            .children(look.map(Look::render))
            .into_any_element()
    }

    /// Where an issue stands, in a line. `None` when its column says it all.
    fn look(&self, issue: &Issue, work: &Work, stage: &Stage, cx: &App) -> Option<Look> {
        let thread = self.boards.read(cx).thread(self.project, issue.number);
        let thread = thread.as_ref().map(|thread| thread.read(cx));
        let (tone, text) = boards::standing(issue, work, stage, thread)?;
        let (icon, color) = match tone {
            Tone::Quiet => (None, palette::subtle()),
            Tone::Busy => (None, palette::running()),
            Tone::Waits => (Some(IconName::MessageSquare), palette::attention()),
            Tone::Trouble => (Some(IconName::TriangleAlert), palette::attention()),
            Tone::ToMerge => (Some(IconName::GitMerge), palette::review()),
        };
        let text = match work.finished_at.filter(|_| *stage == Stage::Done) {
            Some(at) => format!("{text} {}", ago(at)),
            None => text,
        };
        Some(Look { icon, color, text })
    }
}

/// For a command an issue's agent asks to run: allows it, and what's like it
/// in this project from now on. `None` when it's to be asked each time.
pub fn allow_rule_button(
    thread: &Entity<ThreadModel>,
    request: &PermissionRequest,
    rules: Vec<String>,
    cx: &App,
) -> Option<Button> {
    let seat = thread.read(cx).issue?;
    let boards = boards::boards(cx)?;
    let once = request
        .options
        .iter()
        .find(|option| option.kind == PermissionKind::AllowOnce)?
        .id
        .clone();
    if rules.is_empty() {
        return None;
    }
    let (thread, id) = (thread.clone(), request.request_id);
    let rule = rules.join(", ");
    let label = match rule.chars().count() {
        0..=LONGEST_RULE => format!("Always allow {rule}"),
        _ => "Always allow this".into(),
    };
    Some(
        Button::new(SharedString::from(format!(
            "allow-rule-{}-{id}",
            thread.entity_id()
        )))
        .label(label)
        .outline()
        .small()
        .tooltip(format!("{rule}, for every issue on this project's board"))
        .on_click(move |_, _, cx| {
            boards.update(cx, |boards, cx| {
                boards.change(seat.project, cx, |board| {
                    for rule in &rules {
                        board.allow_command(rule);
                    }
                    ((), Vec::new())
                })
            });
            let once = once.clone();
            thread.update(cx, |thread, cx| {
                thread.respond_permission(id, Some(once), cx)
            });
        }),
    )
}

/// An issue's line on its card.
struct Look {
    icon: Option<IconName>,
    color: Hsla,
    text: String,
}

impl Look {
    fn render(self) -> Div {
        h_flex()
            .items_start()
            .gap_1p5()
            .text_xs()
            .text_color(self.color)
            .children(self.icon.map(|name| {
                div()
                    .pt(px(2.))
                    .child(icon(name).with_size(px(12.)).text_color(self.color))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(self.text),
            )
    }
}

fn from(source: &Source) -> Option<String> {
    match source {
        Source::Human => None,
        Source::Agent { issue } => Some(format!("found by T{issue}")),
        Source::GitHub { number, .. } => Some(format!("GitHub #{number}")),
    }
}

fn ago(at: i64) -> String {
    let since = Duration::from_millis(now_ms().saturating_sub(at).max(0) as u64);
    match items::relative_time(since).as_str() {
        "now" => "just now".into(),
        time => format!("{time} ago"),
    }
}

/// A text field's frame.
fn framed(field: impl IntoElement) -> Div {
    div()
        .w_full()
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::base())
        .text_sm()
        .child(field)
}

fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::subtle())
        .child(text.into())
}

fn small(text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .text_xs()
        .text_color(palette::subtle())
        .child(text.into())
}

impl BoardView {
    /// The strip on the side's left edge that drags it wider or narrower; a
    /// double-click puts it back.
    fn render_side_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("board-side-resize")
            .debug_selector(|| "board-side-resize".into())
            .group("board-side-resize")
            .absolute()
            .top_0()
            .left(px(-4.))
            .h_full()
            .w(px(8.))
            .cursor_ew_resize()
            .on_drag(DraggedSide, |_, _, _, cx| cx.new(|_| DraggedSide))
            .on_click(cx.listener(|_, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    cx.set_global(SideWidth(px(SIDE_WIDTH)));
                    save_side_width(cx);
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
                    .group_hover("board-side-resize", |style| {
                        style.bg(palette::accent().opacity(0.5))
                    }),
            )
            .into_any_element()
    }

    /// What's beside the columns: a title, ways to give it the page and to
    /// close it, and the rest.
    fn side_frame(
        &self,
        title: impl Into<SharedString>,
        body: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let full = self.side_full;
        let (size, size_tip, close_tip) = if full {
            (IconName::Shrink, "Back beside the board (Esc)", "Close")
        } else {
            (IconName::Expand, "Give it the whole page", "Close (Esc)")
        };
        v_flex()
            .debug_selector(|| "board-side".into())
            .h_full()
            .bg(palette::panel())
            .map(|side| {
                if full {
                    return side.flex_1().min_w_0();
                }
                side.relative()
                    .flex_shrink_0()
                    .w(side_width(cx))
                    .min_w(px(SIDE_MIN_WIDTH))
                    .max_w(relative(SIDE_SHARE))
                    .border_l_1()
                    .border_color(palette::hairline())
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .pl_4()
                    .pr_2()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(title.into()),
                    )
                    .child(
                        div().debug_selector(|| "board-side-full".into()).child(
                            Button::new("board-side-full")
                                .icon(Icon::new(size))
                                .ghost()
                                .small()
                                .tooltip(size_tip)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.side_full = !this.side_full;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        Button::new("board-side-close")
                            .icon(Icon::new(IconName::Close))
                            .ghost()
                            .small()
                            .tooltip(close_tip)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.show(None, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .id("board-side-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .child(
                        div()
                            .debug_selector(|| "board-side-text".into())
                            .w_full()
                            .when(full, |text| text.max_w(px(READ_WIDTH)).mx_auto().pt_2())
                            .child(body),
                    ),
            )
            // Last, so that it's over the rest.
            .when(!full, |side| side.child(self.render_side_handle(cx)))
            .into_any_element()
    }

    fn render_problem(&self) -> Option<Div> {
        self.problem.as_ref().map(|problem| {
            div()
                .w_full()
                .text_xs()
                .text_color(palette::danger())
                .child(problem.clone())
        })
    }

    fn render_write(&self, issue: Option<u32>, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.title.read(cx).value().trim().is_empty();
        // What it could wait for: anything not merged yet, unless that waits
        // for this one.
        let others: Vec<(u32, String)> = self
            .board(cx)
            .into_iter()
            .flat_map(|board| {
                let tasks = board.issues.tasks.iter();
                tasks.filter(move |task| {
                    let circular = issue.is_some_and(|issue| {
                        task.number == issue || board.issues.waits_for(task.number, issue)
                    });
                    !task.status.is_closed() && !circular
                })
            })
            .map(|task| (task.number, task.title.clone()))
            .collect();
        let deps = (!others.is_empty()).then(|| {
            v_flex()
                .gap_1p5()
                .child(heading("Wait until these are merged"))
                .children(others.into_iter().map(|(number, title)| {
                    let choice = Checkbox::new(("waits-for", number as usize))
                        .text_xs()
                        .label(format!("T{number} · {title}"))
                        .checked(self.deps.contains(&number))
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            if *on {
                                this.deps.insert(number);
                            } else {
                                this.deps.remove(&number);
                            }
                            cx.notify();
                        }));
                    div()
                        .debug_selector(move || format!("waits-for-{number}"))
                        .child(choice)
                }))
        });
        let agent = v_flex()
            .gap_1p5()
            .child(heading("Agent"))
            .child(self.render_agent(Slot::Issue, self.agent.as_ref(), None, cx))
            .when(self.agent.is_some(), |el| {
                el.child(small(
                    "The next free agent takes it, and runs on this instead of its own setting.",
                ))
            });
        let body = v_flex()
            .gap_4()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers.secondary(cx) {
                    this.save_written(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(heading("Title"))
                    .child(framed(Input::new(&self.title).appearance(false))),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(heading("Detail"))
                    .child(framed(Textarea::new(&self.detail).appearance(false))),
            )
            .child(agent)
            .children(deps)
            .when(issue.is_none(), |form| {
                form.child(
                    Checkbox::new("write-later")
                        .text_xs()
                        .label("Set it aside for now")
                        .checked(self.later)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.later = *on;
                            cx.notify();
                        })),
                )
            })
            .children(self.render_problem())
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("write-save")
                            .label(if issue.is_some() { "Save" } else { "Add issue" })
                            .primary()
                            .small()
                            .disabled(empty)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.save_written(window, cx)
                            })),
                    )
                    .child(small("⌘⏎")),
            );
        let title = match issue {
            Some(number) => format!("Edit T{number}"),
            None => "New issue".into(),
        };
        self.side_frame(title, body, cx)
    }
}

impl Render for BoardView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(board) = self.board(cx).cloned() else {
            return div().size_full().into_any_element();
        };
        let shown = self.shown_side();
        let full = shown.is_some() && self.side_full;
        let columns = (!full).then(|| {
            let columns = Column::ALL.into_iter().zip(&self.lists);
            let columns: Vec<AnyElement> = columns
                .map(|(column, list)| self.render_column(&board, column, list, cx))
                .collect();
            div()
                .id("board-columns")
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_x_scroll()
                .track_scroll(&self.scroll)
                .gap_3()
                .px_4()
                .pt_3()
                .children(columns)
        });
        let side = shown.map(|side| match side {
            Side::Issue(number) => self.render_issue(&board, number, cx),
            Side::Write(issue) => self.render_write(issue, cx),
            Side::Settings => self.render_settings(&board, cx),
            Side::Import => self.render_import(&board, cx),
        });
        v_flex()
            .size_full()
            .bg(palette::base())
            .child(self.render_header(&board, cx))
            .children(self.render_notice(&board, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    // Dragging the side's edge: it ends at the page's right.
                    .on_drag_move(cx.listener(|_, event: &DragMoveEvent<DraggedSide>, _, cx| {
                        let widest = event.bounds.size.width * SIDE_SHARE;
                        let width = event.bounds.right() - event.event.position.x;
                        let width = width.min(widest).max(px(SIDE_MIN_WIDTH));
                        cx.set_global(SideWidth(width));
                        cx.notify();
                    }))
                    .children(columns)
                    .children(side),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::Root;
    use gpui_kit::{
        AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
        TestAppContext, VisualTestContext, point, px, size,
    };
    use helm_core::ProjectId;
    use helm_core::board::{AgentPick, Board, Source, Stage};
    use serde_json::json;

    use super::{BoardView, Side, SideWidth, Slot, save_side_width, saved_side_width};
    use crate::boards::{Boards, BoardsGlobal};

    fn open(cx: &mut TestAppContext) -> (Entity<BoardView>, ProjectId, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
            crate::app_state::init_for_tests(cx);
        });
        let boards = cx.new(|_| Boards::new());
        cx.update(|cx| cx.set_global(BoardsGlobal(boards.clone())));
        let project = ProjectId::new();
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let root = std::env::temp_dir();
            let board = cx.new(|cx| BoardView::new(project, root, boards, window, cx));
            view = Some(board.clone());
            Root::new(board, window, cx)
        });
        cx.simulate_resize(size(px(1200.), px(800.)));
        (view.unwrap(), project, cx)
    }

    fn change<R>(
        view: &Entity<BoardView>,
        cx: &mut VisualTestContext,
        change: impl FnOnce(&mut Board) -> R,
    ) -> R {
        let (boards, project) = view.read_with(cx, |view, _| (view.boards.clone(), view.project));
        boards
            .update(cx, |boards, cx| {
                boards.change(project, cx, |board| (change(board), Vec::new()))
            })
            .unwrap()
    }

    fn click(name: &'static str, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        let at = cx.debug_bounds(name).expect(name).center();
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_question_is_answered_from_its_issue(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        change(&view, cx, |board| {
            board
                .add("Pick a colour", "", Source::Human, &[], false, 0)
                .unwrap();
            board.start();
            board.fill(0);
            let question = json!({
                "question": "Which?",
                "options": [{ "label": "Red" }, { "label": "Blue" }],
                "hard_to_undo": false,
            });
            board.call_tool(1, "issue_ask", &question, 0);
            board.turn_ended(1, 0);
        });
        click("issue-1", cx);
        view.read_with(cx, |view, _| assert_eq!(view.side, Some(Side::Issue(1))));
        click("answer-1", cx);
        change(&view, cx, |board| {
            assert_eq!(board.work[&1].questions[0].answer_text().unwrap(), "Blue");
            assert_ne!(board.stage(1), Some(Stage::Asking));
        });
        assert!(cx.debug_bounds("answer-1").is_none());
        // A second click on the card closes it.
        click("issue-1", cx);
        assert!(cx.debug_bounds("board-side").is_none());
    }

    #[gpui_kit::test]
    fn an_issue_is_written_and_added(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        view.update_in(cx, |view, window, cx| {
            view.show(Some(Side::Write(None)), window, cx)
        });
        cx.run_until_parked();
        cx.simulate_input("Fix the footer");
        cx.simulate_keystrokes("secondary-enter");
        cx.run_until_parked();
        change(&view, cx, |board| {
            assert_eq!(board.issues.get(1).unwrap().title, "Fix the footer");
            assert_eq!(board.stage(1), Some(Stage::Ready));
        });
        // The form is ready for the next one, which can start from a message.
        view.update_in(cx, |view, window, cx| {
            assert_eq!(view.title.read(cx).value().as_ref() as &str, "");
            view.fill_in("One line", window, cx);
            assert_eq!(view.title.read(cx).value().as_ref() as &str, "One line");
            assert_eq!(view.detail.read(cx).value().as_ref() as &str, "");
            view.fill_in("The price is off.\nIt shows cents twice.", window, cx);
            assert_eq!(
                view.title.read(cx).value().as_ref() as &str,
                "The price is off."
            );
            assert!(view.detail.read(cx).value().contains("cents twice"));
        });
    }

    #[gpui_kit::test]
    fn an_issue_is_written_for_an_agent_of_its_own(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        let pick = |model: &str| AgentPick {
            harness: "codex-acp".into(),
            model: Some(model.into()),
            reasoning: None,
        };
        let write = |issue, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.show(Some(Side::Write(issue)), window, cx)
            });
            cx.run_until_parked();
        };
        let choose = |agent: Option<AgentPick>, cx: &mut VisualTestContext| {
            view.update(cx, |view, cx| view.choose_agent(Slot::Issue, agent, cx));
            cx.run_until_parked();
        };
        let chosen = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.agent.clone());
        let save = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("secondary-enter");
            cx.run_until_parked();
        };
        let seats = change(&view, cx, |board| board.settings.seats.clone());
        write(None, cx);
        cx.simulate_input("Fix the footer");
        choose(Some(pick("big")), cx);
        save(cx);
        // The next one is left to the board again.
        assert_eq!(chosen(cx), None);
        cx.simulate_input("Fix the header");
        save(cx);
        change(&view, cx, |board| {
            assert_eq!(board.work[&1].agent, Some(pick("big")));
            assert_eq!(board.work[&2].agent, None);
            assert_eq!(board.settings.seats, seats);
        });

        // Changing the text keeps it, and it can be changed or taken back.
        write(Some(1), cx);
        assert_eq!(chosen(cx), Some(pick("big")));
        save(cx);
        change(&view, cx, |board| {
            assert_eq!(board.work[&1].agent, Some(pick("big")))
        });
        for agent in [Some(pick("small")), None] {
            write(Some(1), cx);
            choose(agent.clone(), cx);
            save(cx);
            change(&view, cx, |board| assert_eq!(board.work[&1].agent, agent));
        }
        // What was chosen but not saved isn't there the next time.
        write(Some(1), cx);
        choose(Some(pick("big")), cx);
        write(Some(2), cx);
        assert_eq!(chosen(cx), None);
    }

    #[gpui_kit::test]
    fn a_seats_agent_is_chosen_with_the_same_menus(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        view.update_in(cx, |view, window, cx| {
            view.show(Some(Side::Settings), window, cx)
        });
        let before = change(&view, cx, |board| board.settings.seats.clone());
        let pick = AgentPick {
            harness: "codex-acp".into(),
            model: Some("big".into()),
            reasoning: Some("high".into()),
        };
        view.update(cx, |view, cx| {
            view.choose_agent(Slot::Seat(1), Some(pick.clone()), cx);
            // A place can't be without one.
            view.choose_agent(Slot::Seat(1), None, cx);
        });
        cx.run_until_parked();
        change(&view, cx, |board| {
            let seats = &board.settings.seats;
            assert_eq!(seats[0], before[0]);
            assert_eq!(
                (&seats[1].handle, seats[1].pick()),
                (&before[1].handle, pick)
            );
        });
    }

    #[gpui_kit::test]
    fn the_side_is_dragged_wider_and_put_back(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        view.update_in(cx, |view, window, cx| {
            view.show(Some(Side::Write(None)), window, cx)
        });
        let width = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let side = cx.debug_bounds("board-side").unwrap();
            assert_eq!(side.right(), px(1200.), "{side:?}");
            side.size.width
        };
        assert_eq!(width(cx), px(440.));
        // It leaves the columns some room, and stays wide enough to use.
        for (to, wide) in [(500., 700.), (20., 900.), (1190., 360.)] {
            let from = cx.debug_bounds("board-side-resize").unwrap().center();
            let to = point(px(to), from.y);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            // The first move starts the drag, and those after it size the side.
            for at in [from + point(px(6.), px(0.)), to, to] {
                cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
            }
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            assert_eq!(width(cx), px(wide));
        }
        let edge = cx.debug_bounds("board-side-resize").unwrap().center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position: edge,
                click_count,
                ..Default::default()
            });
            cx.simulate_event(MouseUpEvent {
                position: edge,
                click_count,
                ..Default::default()
            });
        }
        assert_eq!(width(cx), px(440.));
        // A narrower window gets a narrower side.
        cx.update(|_, cx| cx.set_global(SideWidth(px(900.))));
        view.update(cx, |_, cx| cx.notify());
        cx.simulate_resize(size(px(700.), px(800.)));
        cx.run_until_parked();
        let side = cx.debug_bounds("board-side").unwrap();
        assert_eq!((side.size.width, side.right()), (px(525.), px(700.)));
    }

    #[gpui_kit::test]
    fn the_width_is_kept_for_the_next_run(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let store = helm_store::Store::open(&folder.path().join("helm.db")).unwrap();
        cx.update(|cx| {
            crate::app_state::init_with_store_for_tests(store.clone(), cx);
            assert_eq!(saved_side_width(cx), 440.);
            cx.set_global(SideWidth(px(612.)));
            save_side_width(cx);
            store.flush();
            assert_eq!(saved_side_width(cx), 612.);
        });
    }

    #[gpui_kit::test]
    fn the_side_takes_the_page_and_steps_back(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        change(&view, cx, |board| {
            board
                .add("Read me", "At length", Source::Human, &[], false, 0)
                .unwrap()
        });
        click("issue-1", cx);
        view.update_in(cx, |view, window, cx| {
            view.say
                .update(cx, |say, cx| say.set_value("Half typed", window, cx))
        });
        click("board-side-full", cx);
        let side = cx.debug_bounds("board-side").unwrap();
        assert_eq!((side.left(), side.right()), (px(0.), px(1200.)));
        let text = cx.debug_bounds("board-side-text").unwrap();
        assert_eq!(text.size.width, px(760.));
        assert_eq!(text.center().x, px(600.));
        assert!(cx.debug_bounds("board-ToDo").is_none());
        assert!(cx.debug_bounds("board-side-resize").is_none());
        // Esc puts it back beside the board with what was typed, then closes it.
        let esc = |cx: &mut VisualTestContext| {
            let closed = view.update_in(cx, |view, window, cx| view.close_side(window, cx));
            cx.run_until_parked();
            closed
        };
        assert!(esc(cx));
        assert_eq!(cx.debug_bounds("board-side").unwrap().size.width, px(440.));
        assert!(cx.debug_bounds("board-ToDo").is_some());
        view.read_with(cx, |view, cx| {
            assert_eq!(view.say.read(cx).value().as_ref() as &str, "Half typed")
        });
        assert!(esc(cx));
        assert!(cx.debug_bounds("board-side").is_none());
        assert!(!esc(cx));
        // The next one opens beside the board again.
        click("issue-1", cx);
        click("board-side-full", cx);
        view.update_in(cx, |view, window, cx| view.show(None, window, cx));
        click("issue-1", cx);
        assert_eq!(cx.debug_bounds("board-side").unwrap().size.width, px(440.));
    }

    #[gpui_kit::test]
    fn the_side_is_put_away_and_comes_back_as_it_was(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        let toggle = |cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| view.toggle_side(window, cx));
            cx.run_until_parked();
            let shown = view.read_with(cx, |view, _| view.shown_side());
            assert_eq!(shown.is_some(), cx.debug_bounds("board-side").is_some());
            shown
        };
        // An empty board has only an issue to write.
        assert_eq!(toggle(cx), Some(Side::Write(None)));
        cx.simulate_input("Fix the foo");
        assert_eq!(toggle(cx), None);
        assert_eq!(toggle(cx), Some(Side::Write(None)));
        cx.simulate_input("ter");
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.title.read(cx).value().as_ref() as &str,
                "Fix the footer"
            )
        });
        // Closing it is for good.
        view.update_in(cx, |view, window, cx| assert!(view.close_side(window, cx)));

        change(&view, cx, |board| {
            for title in ["First", "Second", "Third"] {
                board.add(title, "", Source::Human, &[], false, 0).unwrap();
            }
        });
        assert_eq!(toggle(cx), Some(Side::Issue(1)));
        // The one last looked at comes back, with what was typed about it.
        click("issue-3", cx);
        view.update_in(cx, |view, window, cx| {
            view.say
                .update(cx, |say, cx| say.set_value("Half typed", window, cx))
        });
        let said = |view: &BoardView, cx: &gpui_kit::App| view.say.read(cx).value().to_string();
        click("board-side-full", cx);
        assert_eq!(toggle(cx), None);
        assert!(cx.debug_bounds("board-ToDo").is_some());
        // With nothing in view, Esc is for the page.
        view.update_in(cx, |view, window, cx| assert!(!view.close_side(window, cx)));
        assert_eq!(toggle(cx), Some(Side::Issue(3)));
        assert_eq!(cx.debug_bounds("board-side").unwrap().size.width, px(440.));
        view.read_with(cx, |view, cx| assert_eq!(said(view, cx), "Half typed"));
        // Its card brings it back too.
        toggle(cx);
        click("issue-3", cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.shown_side(), Some(Side::Issue(3)));
            assert_eq!(said(view, cx), "Half typed");
        });
        // Closed, it still opens on that one, until it leaves the board.
        view.update_in(cx, |view, window, cx| view.show(None, window, cx));
        assert_eq!(toggle(cx), Some(Side::Issue(3)));
        view.read_with(cx, |view, cx| assert_eq!(said(view, cx), ""));
        view.update_in(cx, |view, window, cx| view.show(None, window, cx));
        change(&view, cx, |board| {
            board.cancel(3, 0);
            // This one waits on the human.
            board.start();
            board.fill(0);
            let question = json!({
                "question": "Which?",
                "options": [{ "label": "Red" }, { "label": "Blue" }],
                "hard_to_undo": false,
            });
            board.call_tool(2, "issue_ask", &question, 0);
            board.turn_ended(2, 0);
        });
        assert_eq!(toggle(cx), Some(Side::Issue(2)));
    }

    #[gpui_kit::test]
    fn what_an_issue_waits_for_is_changed_in_its_form(cx: &mut TestAppContext) {
        let (view, _, cx) = open(cx);
        change(&view, cx, |board| {
            for (title, deps) in [("One", &[][..]), ("Two", &[1]), ("Three", &[2])] {
                board.add(title, "", Source::Human, deps, false, 0).unwrap();
            }
        });
        let edit = |number: u32, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.show(Some(Side::Write(Some(number))), window, cx)
            });
            cx.run_until_parked();
        };
        let save = |cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| view.save_written(window, cx));
            cx.run_until_parked();
        };
        let waits = |number: u32, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let board = view.board(cx).unwrap();
                board.issue(number).unwrap().0.deps.clone()
            })
        };
        // Not itself, or what waits for it.
        edit(2, cx);
        assert!(cx.debug_bounds("waits-for-1").is_some());
        assert!(cx.debug_bounds("waits-for-2").is_none());
        assert!(cx.debug_bounds("waits-for-3").is_none());
        save(cx);
        assert_eq!(waits(2, cx), [1], "as it was");

        edit(3, cx);
        click("waits-for-1", cx);
        click("waits-for-2", cx);
        save(cx);
        assert_eq!(waits(3, cx), [1]);
        edit(3, cx);
        click("waits-for-1", cx);
        save(cx);
        assert_eq!(waits(3, cx), [0; 0]);
        change(&view, cx, |board| {
            assert_eq!(board.stage(3), Some(Stage::Ready))
        });
    }

    #[gpui_kit::test]
    fn the_columns_share_the_width_and_scroll_when_it_is_short(cx: &mut TestAppContext) {
        let (_, _, cx) = open(cx);
        for (width, fits) in [(px(1200.), true), (px(700.), false)] {
            cx.simulate_resize(size(width, px(800.)));
            cx.run_until_parked();
            let first = cx.debug_bounds("board-ToDo").unwrap();
            let last = cx.debug_bounds("board-Done").unwrap();
            assert_eq!(first.size.width, last.size.width);
            assert!(first.size.width >= px(220.));
            assert_eq!(last.right() <= width, fits, "{last:?}");
        }
    }
}
