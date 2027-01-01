//! The thread view: transcript, plan, and composer for one `ThreadModel`.

mod attach;
mod background;
mod queue;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp, Textarea, TextareaState,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::{
    Attachment, ConfigCategory, ConfigKind, ConfigOption, Item, NoticeSeverity, PermissionKind,
    PermissionOutcome, PlanEntry, PlanStatus, StopReason, ToolCall, ToolContent, ToolKind,
    ToolStatus, TurnOrigin, plan_outcome, plan_step,
};

use crate::app_state::AppState;
use crate::board_view::allow_rule_button;
use crate::commands::{self, Run};
use crate::completions::{self, Trigger, TriggerKind};
use crate::file_links::{self, Click, Found};
use crate::items::{self, display_path, icon};
use crate::login_terminal::login_label;
use crate::theme::palette;
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};

/// How long a listing of the project's files serves `@` mentions before the
/// next `@` lists them again.
const FILES_FRESH_FOR: Duration = Duration::from_secs(15);

/// How long a Copy button says "Copied".
const COPIED_FOR: Duration = Duration::from_millis(1500);

pub enum ThreadViewEvent {
    /// The human pressed Run on a command the agent showed: run it in a
    /// terminal in the thread's folder.
    Run(String),
    /// The human wants something they said on the project's board.
    Issue(String),
    /// The human clicked a file the agent named, to read it.
    Read(Found),
}

/// A Copy button: the item it's in and, for a code block in a message, where
/// that starts.
type CopyButton = (usize, Option<usize>);

/// The menu of completions over the composer, while the word at the caret
/// starts with `/` (the agent's commands) or `@` (the project's files).
struct CompletionMenu {
    trigger: Trigger,
    rows: Vec<CompletionRow>,
    selected: usize,
}

enum CompletionRow {
    Command { name: String, description: String },
    File(String),
}

impl CompletionRow {
    /// What picking it puts in the message.
    fn text(&self) -> String {
        match self {
            CompletionRow::Command { name, .. } => format!("/{name}"),
            CompletionRow::File(path) => completions::mention(path),
        }
    }
}

/// How tall the message box's text is while it's one line.
const ONE_LINE: f32 = 36.;

/// A cached Markdown document and how much of the item's text it has seen.
struct MarkdownCache {
    state: Entity<TextViewState>,
    /// What the document shows: the text with the files it names as links.
    marked: String,
    synced_len: usize,
}

pub struct ThreadView {
    thread: Entity<ThreadModel>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    /// What's attached to the message in the composer.
    attached: attach::Attachments,
    /// The composer's placeholder as last set.
    placeholder: String,
    completion: Option<CompletionMenu>,
    completion_scroll: ScrollHandle,
    /// The project's files, for `@` mentions; `None` until listed, or
    /// outside a git repository.
    files: Option<Arc<Vec<String>>>,
    files_listed: Option<Instant>,
    files_task: Option<Task<()>>,
    markdown: HashMap<usize, MarkdownCache>,
    /// What the messages name that may be a file, and whether there is one.
    named: HashMap<String, bool>,
    /// Whether a turn was under way when the transcript last changed.
    in_turn: bool,
    /// Items whose default expansion the user toggled.
    toggled: HashSet<usize>,
    /// Groups of tool calls the user opened, by their first item.
    open_groups: HashSet<usize>,
    /// The groups of tool calls as last drawn, to find rows that join or
    /// leave one.
    groups: Vec<Range<usize>>,
    /// Shown under the last row while the agent is at work.
    working: Entity<Working>,
    /// What the agent left running.
    background: Entity<background::BackgroundList>,
    /// Whether the last row was drawn with it, to measure that row again
    /// when it comes or goes.
    working_shown: bool,
    /// The step of its plan the agent is on, and whether all of them show.
    plan_line: Entity<PlanLine>,
    plan_open: bool,
    plan_scroll: ScrollHandle,
    /// The step last brought into view.
    plan_at: Option<usize>,
    /// The sign-in card's API key field, once opened.
    api_key: Entity<InputState>,
    entering_key: bool,
    /// The Copy button last pressed, while it says so.
    copied: Option<CopyButton>,
    copied_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ThreadViewEvent> for ThreadView {}

impl ThreadView {
    pub fn new(thread: Entity<ThreadModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let count = thread.read(cx).transcript.len();
        let scroller = cx.new(|cx| MessageScrollerState::new(count, cx));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
        });
        let api_key = items::api_key_input(window, cx);
        let working = cx.new(|_| Working {
            thread: thread.clone(),
            says: items::doing_label(None).into(),
            said_at: None,
            next: items::doing_label(None).into(),
        });
        let working_shown = Working::shows(thread.read(cx));
        let in_turn = thread.read(cx).transcript.open_turn().is_some();
        let background = cx.new(|cx| background::BackgroundList::new(thread.clone(), cx));
        let plan_line = cx.new(|_| PlanLine {
            thread: thread.clone(),
        });

        let subscriptions = vec![
            cx.subscribe_in(&composer, window, Self::on_composer_event),
            // The caret moving out of the word closes the menu.
            cx.observe(&composer, |this, _, cx| this.follow_caret(cx)),
            cx.subscribe(
                &thread,
                |this, _, event: &ThreadModelEvent, cx| match event {
                    ThreadModelEvent::Transcript => this.sync_transcript(cx),
                    ThreadModelEvent::Status => this.sync_working(cx),
                    ThreadModelEvent::LoginRequested(_)
                    | ThreadModelEvent::Attention(_)
                    // Its board sees to that.
                    | ThreadModelEvent::Referred(_) => {}
                },
            ),
        ];

        Self {
            thread,
            scroller,
            composer,
            attached: Default::default(),
            placeholder: String::new(),
            completion: None,
            completion_scroll: ScrollHandle::new(),
            files: None,
            files_listed: None,
            files_task: None,
            markdown: HashMap::new(),
            named: HashMap::new(),
            in_turn,
            toggled: HashSet::new(),
            open_groups: HashSet::new(),
            groups: Vec::new(),
            working,
            working_shown,
            plan_line,
            background,
            plan_open: false,
            plan_scroll: ScrollHandle::new(),
            plan_at: None,
            api_key,
            entering_key: false,
            copied: None,
            copied_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn thread(&self) -> &Entity<ThreadModel> {
        &self.thread
    }

    /// Puts `text` in the composer (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.set_value(text.replace("\\n", "\n"), window, cx);
            composer.focus(window, cx);
        });
        cx.on_next_frame(window, |_, _, cx| cx.notify());
    }

    /// Pastes `item` in the composer (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn dev_paste(&mut self, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if !self.paste(item, window, cx)
            && let Some(text) = item.text()
        {
            self.add_to_draft(&text, window, cx);
        }
    }

    /// Adds a line to what's in the composer, keeping any draft, with the
    /// cursor at its end.
    pub fn add_to_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            let draft = composer.value().trim_end().to_string();
            let draft = if draft.is_empty() {
                text.to_string()
            } else {
                format!("{draft}\n\n{text}")
            };
            composer.set_value(draft, window, cx);
            composer.focus(window, cx);
        });
        cx.on_next_frame(window, |_, _, cx| cx.notify());
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    fn on_composer_event(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter {
                shift: false,
                secondary,
            } => self.send_draft(*secondary, window, cx),
            InputEvent::Change => {
                // There's more to say: it goes when they press Enter again.
                self.attached.send_when_ready = false;
                self.update_completion(cx);
            }
            InputEvent::Blur => self.close_completion(cx),
            _ => {}
        }
    }

    /// The word at the caret, when it asks for completions (nothing is
    /// selected, and it starts with `/` or `@`).
    fn composer_trigger(&self, cx: &App) -> Option<Trigger> {
        let composer = self.composer.read(cx);
        if !composer.selected_range().is_empty() {
            return None;
        }
        completions::trigger_at(&composer.value(), composer.cursor())
    }

    /// Opens, refilters or closes the menu for the word at the caret.
    fn update_completion(&mut self, cx: &mut Context<Self>) {
        let Some(trigger) = self.composer_trigger(cx) else {
            self.close_completion(cx);
            return;
        };
        let rows: Vec<CompletionRow> = match trigger.kind {
            TriggerKind::Command => {
                completions::matching_commands(&self.thread.read(cx).commands(cx), &trigger.query)
                    .into_iter()
                    .map(|command| CompletionRow::Command {
                        name: command.name.clone(),
                        description: command.description.clone(),
                    })
                    .collect()
            }
            TriggerKind::File => {
                self.list_files(cx);
                self.files
                    .as_ref()
                    .map(|files| {
                        completions::matching_files(files, &trigger.query, completions::MAX_FILES)
                            .into_iter()
                            .map(|path| CompletionRow::File(path.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        };
        if rows.is_empty() {
            self.close_completion(cx);
            return;
        }
        // The same word keeps its row; a new query starts at the best match.
        let selected = match &self.completion {
            Some(menu) if menu.trigger == trigger => menu.selected.min(rows.len() - 1),
            _ => 0,
        };
        self.completion = Some(CompletionMenu {
            trigger,
            rows,
            selected,
        });
        self.completion_scroll.scroll_to_item(selected);
        cx.notify();
    }

    fn close_completion(&mut self, cx: &mut Context<Self>) {
        if self.completion.take().is_some() {
            cx.notify();
        }
    }

    /// Closes the menu when the caret leaves the word it was opened for.
    fn follow_caret(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = &self.completion else {
            return;
        };
        if self.composer_trigger(cx).as_ref() != Some(&menu.trigger) {
            self.update_completion(cx);
        }
    }

    /// Lists the project's files in the background, unless a listing is
    /// fresh or under way; the menu updates when it's done.
    fn list_files(&mut self, cx: &mut Context<Self>) {
        let fresh = self
            .files_listed
            .is_some_and(|listed| listed.elapsed() < FILES_FRESH_FOR);
        if fresh || self.files_task.is_some() {
            return;
        }
        let root = self.thread.read(cx).root.clone();
        self.files_task = Some(cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async move {
                    helm_git::Repo::discover(&root).and_then(|repo| repo.list_files().ok())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.files_task = None;
                this.files_listed = Some(Instant::now());
                this.files = files.map(Arc::new);
                if this
                    .completion
                    .as_ref()
                    .is_none_or(|menu| menu.trigger.kind == TriggerKind::File)
                {
                    this.update_completion(cx);
                }
            });
        }));
    }

    /// Whether the menu is up and takes the arrow keys, Enter, Tab and Esc.
    fn completing(&self) -> bool {
        self.completion.is_some()
    }

    fn move_completion(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.completion else {
            return;
        };
        let len = menu.rows.len() as isize;
        menu.selected = (menu.selected as isize + step).rem_euclid(len) as usize;
        self.completion_scroll.scroll_to_item(menu.selected);
        cx.notify();
    }

    /// Puts the chosen row in the message in place of the word at the caret.
    fn accept_completion(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.completion.take() else {
            return;
        };
        cx.notify();
        let Some(pick) = menu.rows.get(row).map(CompletionRow::text) else {
            return;
        };
        // Only while the word is still the one the menu is for.
        if self.composer_trigger(cx).as_ref() != Some(&menu.trigger) {
            return;
        }
        self.composer.update(cx, |composer, cx| {
            let (range, insert) =
                completions::completion_edit(&composer.value(), &menu.trigger, &pick);
            composer.set_selected_range(range, cx);
            composer.replace(insert, window, cx);
            composer.focus(window, cx);
        });
    }

    fn on_completion_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.completing() {
            self.move_completion(-1, cx);
            cx.stop_propagation();
        }
    }

    fn on_completion_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.completing() {
            self.move_completion(1, cx);
            cx.stop_propagation();
        }
    }

    /// Enter picks the row, or sends when the word is already what the row
    /// would put there; Shift-Enter and ⌘-Enter keep their meaning.
    fn on_completion_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if !self.completing() || action.shift || action.secondary {
            return;
        }
        if self.selected_is_typed(cx) {
            self.close_completion(cx);
            return;
        }
        self.pick_selected(window, cx);
        cx.stop_propagation();
    }

    /// Whether the word at the caret already reads as the selected row.
    fn selected_is_typed(&self, cx: &App) -> bool {
        let Some(menu) = &self.completion else {
            return false;
        };
        let Some(row) = menu.rows.get(menu.selected) else {
            return false;
        };
        let text = self.composer.read(cx).value();
        text.get(menu.trigger.range.clone()) == Some(row.text().as_str())
    }

    fn on_completion_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.completing() {
            self.pick_selected(window, cx);
            cx.stop_propagation();
        }
    }

    fn on_completion_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.completing() {
            self.close_completion(cx);
            cx.stop_propagation();
        }
    }

    fn pick_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.completion.as_ref().map_or(0, |menu| menu.selected);
        self.accept_completion(selected, window, cx);
    }

    fn render_completion(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.completion.as_ref()?;
        let mono = cx.theme().mono_font_family.clone();
        let rows = menu.rows.iter().enumerate().map(|(index, row)| {
            let selected = index == menu.selected;
            let content = match row {
                CompletionRow::Command { name, description } => h_flex()
                    .min_w_0()
                    .gap_3()
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono.clone())
                            .text_sm()
                            .text_color(palette::text())
                            .child(format!("/{name}")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(palette::subtle())
                            .child(description.clone()),
                    ),
                CompletionRow::File(path) => {
                    let (dir, name) = match path.rsplit_once('/') {
                        Some((dir, name)) => (Some(dir.to_string()), name.to_string()),
                        None => (None, path.clone()),
                    };
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(icon(IconName::FileText).text_color(palette::subtle()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(320.))
                                .truncate()
                                .text_sm()
                                .text_color(palette::text())
                                .child(name),
                        )
                        .children(dir.map(|dir| {
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(palette::subtle())
                                .child(dir)
                        }))
                }
            };
            div()
                .id(("completion", index))
                .w_full()
                .min_w_0()
                .px_3()
                .py(px(6.))
                .rounded_md()
                .cursor_pointer()
                .when(selected, |row| row.bg(palette::selected()))
                .when(!selected, |row| row.hover(|row| row.bg(palette::hover())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.accept_completion(index, window, cx);
                    }),
                )
                .child(content)
        });
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(relative(1.))
                .pb_2()
                .child(
                    div()
                        .id("completions")
                        .occlude()
                        .w_full()
                        .max_h(px(280.))
                        .p_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.completion_scroll)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(palette::hairline())
                        .bg(palette::panel_raised())
                        .shadow_lg()
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_draft(false, window, cx);
    }

    /// Sends what's in the message box: behind the turn under way, or into it
    /// with `now`. With nothing there, `now` sends what's queued.
    fn send_draft(&mut self, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        if text.trim().is_empty() && self.attached.is_empty() {
            if now {
                self.thread
                    .update(cx, |thread, cx| thread.send_now(None, cx));
            }
            return;
        }
        self.attached.now = now;
        let Some(attachments) = self.take_attached(cx) else {
            return;
        };
        self.close_completion(cx);
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
        self.thread.update(cx, |thread, cx| {
            if now {
                thread.send_into_turn(text, attachments, cx)
            } else {
                thread.send_with_attachments(text, attachments, cx)
            }
        });
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.thread.update(cx, |thread, cx| thread.cancel(cx));
    }

    /// Shows or hides the working indicator under the last row as the
    /// agent starts and stops working.
    fn sync_working(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread.read(cx);
        let working = Working::shows(thread);
        let len = thread.transcript.len();
        let doing = items::doing_label(thread.transcript.doing());
        let starts = working && !self.working_shown;
        self.working.update(cx, |working, _| {
            working.next = doing.into();
            // What it said in the turn before is over.
            if starts {
                working.says = working.next.clone();
                working.said_at = None;
            }
        });
        if working != self.working_shown {
            self.working_shown = working;
            if len > 0 {
                self.scroller.update(cx, |scroller, cx| {
                    scroller.remeasure_items(len - 1..len, cx)
                });
            }
        }
        cx.notify();
    }

    /// Whether the row at `index` is what the agent is thinking right now.
    /// It shows only when it's opened, from the working indicator: a row that
    /// comes and goes with every thought draws the eye from what matters.
    fn is_thinking(&self, index: usize, cx: &App) -> bool {
        let transcript = &self.thread.read(cx).transcript;
        self.working_shown
            && index + 1 == transcript.len()
            && matches!(
                transcript.item(index),
                Some(Item::Thought { done: false, .. })
            )
    }

    /// The working indicator, under the row at `index` when that's the last
    /// one and the agent is at work. A click opens what it's thinking.
    fn working_under(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let last = index + 1 == self.thread.read(cx).transcript.len();
        if !last || !self.working_shown {
            return None;
        }
        let thinking = self.is_thinking(index, cx);
        let tip = if self.is_expanded(index, false) {
            "Hide its thinking"
        } else {
            "Show its thinking"
        };
        Some(
            h_flex()
                .pb_3()
                .child(
                    div()
                        .id("working")
                        .min_w_0()
                        .child(self.working.clone())
                        .when(thinking, |line| {
                            line.cursor_pointer()
                                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.toggle(index, cx)
                                }))
                        }),
                )
                .into_any_element(),
        )
    }

    /// A row that shows nothing itself, with the working indicator when that
    /// goes under it.
    fn render_hidden(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.working_under(index, cx) {
            Some(working) => h_flex()
                .w_full()
                .justify_center()
                .px_6()
                // The row before has space under it already.
                .pt_1()
                .child(div().w_full().max_w(px(780.)).child(working))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// Brings the virtual list and cached Markdown in line with the transcript.
    fn sync_transcript(&mut self, cx: &mut Context<Self>) {
        let len = self.thread.read(cx).transcript.len();
        // The transcript was replaced (a new thread changed its agent): the
        // cached Markdown belongs to items that are gone.
        if len < self.scroller.read(cx).item_count() {
            self.markdown.clear();
            self.toggled.clear();
            self.open_groups.clear();
            self.groups.clear();
        }
        let thread = self.thread.read(cx);
        // Rows that joined or left a group change height, wherever they are
        // (a call can turn out to edit a file after more calls came in). A
        // group that only grew at its end needs nothing: new rows are
        // measured as they come.
        let groups = thread.transcript.tool_groups();
        let mut regrouped = regrouped_rows(&self.groups, &groups);
        // What the human opened to read stays in view when it joins a group.
        for group in groups_to_open(&self.groups, &groups, &self.toggled) {
            if self.open_groups.insert(group.start) {
                regrouped.push(group);
            }
        }
        // A turn that ended may have made files its messages name.
        let in_turn = thread.transcript.open_turn().is_some();
        let ended = std::mem::replace(&mut self.in_turn, in_turn) && !in_turn;
        if ended {
            self.named.retain(|_, there| *there);
        }
        let mut changed: Vec<(usize, String)> = Vec::new();
        for (&index, cache) in &self.markdown {
            if let Some(text) = item_markdown(thread.transcript.item(index))
                && (ended || text.len() > cache.synced_len)
            {
                changed.push((index, text.to_string()));
            }
        }

        let mut remeasure = Vec::new();
        for (index, text) in changed {
            let marked = self.mark_files(index, &text, cx);
            if let Some(cache) = self.markdown.get_mut(&index) {
                cache.synced_len = text.len();
                if cache.marked != marked {
                    cache
                        .state
                        .update(cx, |state, cx| state.set_text(&marked, cx));
                    cache.marked = marked;
                    remeasure.push(index);
                }
            }
        }

        self.groups = groups;
        self.scroller.update(cx, |scroller, cx| {
            let count = scroller.item_count();
            if len > count {
                scroller.append(len - count, cx);
            } else if len < count {
                scroller.reset(len, cx);
            }
            for rows in regrouped {
                let rows = rows.start.min(len)..rows.end.min(len);
                if !rows.is_empty() {
                    scroller.remeasure_items(rows, cx);
                }
            }
            // Cards change height when tools update or permissions resolve.
            let start = count.saturating_sub(4);
            if start < len.min(count) {
                scroller.remeasure_items(start..len.min(count), cx);
            }
            for index in remeasure {
                if index < len {
                    scroller.remeasure_items(index..index + 1, cx);
                }
            }
        });
        // A turn that opened or ended brings the working indicator or takes
        // it away.
        self.sync_working(cx);
    }

    fn markdown_state(
        &mut self,
        index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        if let Some(cache) = self.markdown.get(&index) {
            return cache.state.clone();
        }
        let marked = self.mark_files(index, text, cx);
        let state = cx.new(|cx| TextViewState::markdown(&marked, cx).selectable(true));
        self.markdown.insert(
            index,
            MarkdownCache {
                state: state.clone(),
                marked,
                synced_len: text.len(),
            },
        );
        state
    }

    /// The item's `text` with the files it names as links.
    fn mark_files(&mut self, index: usize, text: &str, cx: &App) -> String {
        let growing = self.is_growing(index, cx);
        let root = &self.thread.read(cx).root;
        file_links::mark(text, growing, |name| match self.named.get(name) {
            Some(there) => *there,
            None => {
                let there = file_links::find(root, name).is_some();
                self.named.insert(name.to_string(), there);
                there
            }
        })
    }

    /// Whether the agent may still add to an item: it's from the turn under
    /// way.
    fn is_growing(&self, index: usize, cx: &App) -> bool {
        let transcript = &self.thread.read(cx).transcript;
        transcript.open_turn().is_some()
            && !(index + 1..transcript.len())
                .any(|later| matches!(transcript.item(later), Some(Item::User { .. })))
    }

    /// `text` with links that say where they go, and open files in Helm.
    fn with_links(&self, text: TextView, cx: &mut Context<Self>) -> TextView {
        let root = self.thread.read(cx).root.clone();
        let from = root.clone();
        let view = cx.entity().downgrade();
        text.link_tooltip(move |url, window, cx| {
            let (place, does) = file_links::describe(&root, url);
            Tooltip::element(move |_, _| {
                v_flex()
                    .max_w(px(480.))
                    .child(place.clone())
                    .children(does.map(|does| div().text_color(palette::muted()).child(does)))
            })
            .build(window, cx)
        })
        .on_link_click(move |url, event, _, cx| {
            let pressed = match event {
                ClickEvent::Mouse(click) => click.up.button == MouseButton::Left,
                _ => true,
            };
            // A double click is one click.
            if !pressed || event.click_count() > 1 {
                return;
            }
            match file_links::click(&from, url) {
                Click::Read(found) => {
                    let _ = view.update(cx, |_, cx| cx.emit(ThreadViewEvent::Read(found)));
                }
                Click::Open(path) => cx.open_with_system(&path),
                Click::Reveal(path) => cx.reveal_path(&path),
                Click::Url => cx.open_url(url),
            }
        })
    }

    fn is_expanded(&self, index: usize, default: bool) -> bool {
        default != self.toggled.contains(&index)
    }

    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.toggled.remove(&index) {
            self.toggled.insert(index);
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(index..index + 1, cx)
        });
        cx.notify();
    }

    fn toggle_group(&mut self, start: usize, cx: &mut Context<Self>) {
        // The group as it is now: calls may have joined since it was drawn.
        let Some(group) = self.thread.read(cx).transcript.tool_group(start) else {
            return;
        };
        if !self.open_groups.remove(&group.start) {
            self.open_groups.insert(group.start);
        }
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(group, cx));
        cx.notify();
    }

    fn render_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.thread.read(cx).transcript.item(index).cloned() else {
            return div().into_any_element();
        };
        // A run of tool calls, and the thinking around them, shows as one
        // row until it's opened.
        let group = self.thread.read(cx).transcript.tool_group(index);
        let open = group
            .as_ref()
            .is_some_and(|group| self.open_groups.contains(&group.start));
        if let Some(group) = &group
            && index != group.start
            && !open
        {
            return self.render_hidden(index, cx);
        }
        if self.is_thinking(index, cx) && !self.is_expanded(index, false) {
            return self.render_hidden(index, cx);
        }
        let body = match item {
            Item::User {
                text,
                origin,
                attachments,
                ..
            } => self.render_user(index, text, origin, &attachments, cx),
            Item::Agent { text, .. } => {
                let state = self.markdown_state(index, &text, cx);
                div()
                    .w_full()
                    .text_sm()
                    .text_color(palette::text())
                    .child(self.render_reply(index, &state, cx))
                    .into_any_element()
            }
            Item::Thought { text, .. } => self.render_thought(index, text, group.is_some(), cx),
            Item::Tool(call) => self.render_tool(index, call, window, cx),
            Item::Permission { request, outcome } => self.render_permission(request, outcome, cx),
            Item::TurnEnd {
                stop_reason,
                error,
                duration_ms,
                usage,
                plan,
                ..
            } => {
                let end = TurnEnded {
                    stop_reason,
                    error,
                    duration_ms,
                    usage,
                    plan,
                };
                self.render_turn_end(index, end, cx)
            }
            Item::Notice { severity, text } => {
                let color = match severity {
                    NoticeSeverity::Error => palette::danger(),
                    NoticeSeverity::Warning => palette::attention(),
                    NoticeSeverity::Info => palette::running(),
                };
                v_flex()
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(color.opacity(0.4))
                    .bg(color.opacity(0.06))
                    .text_sm()
                    .child(TextView::markdown(
                        SharedString::from(format!("notice-{index}")),
                        text,
                    ))
                    .into_any_element()
            }
        };
        let body = match &group {
            Some(group) if index == group.start => {
                let header = self.render_tool_group(group.clone(), open, cx);
                v_flex()
                    .w_full()
                    .child(header)
                    .when(open, |el| el.child(in_group(body)))
                    .into_any_element()
            }
            Some(_) => in_group(body),
            None => body,
        };
        // An open group's rows touch, so the line down their side is
        // unbroken.
        let (top, bottom) = match &group {
            Some(group) if open => (index == group.start, index + 1 == group.end),
            _ => (true, true),
        };
        let working = self.working_under(index, cx);
        // Keep the transcript at a readable measure, centered in wide windows.
        h_flex()
            .w_full()
            .justify_center()
            .px_6()
            .when(top, |row| row.pt_1())
            .when(bottom, |row| row.pb_1())
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(780.))
                    .child(body)
                    .children(working.map(|working| div().pt_2().child(working))),
            )
            .into_any_element()
    }

    fn render_user(
        &mut self,
        index: usize,
        text: String,
        origin: TurnOrigin,
        attachments: &[Attachment],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match origin {
            TurnOrigin::Messages => {
                if let Some(messages) = helm_core::swarm::parse_delivery(&text) {
                    return render_incoming(index, messages);
                }
            }
            TurnOrigin::System => return render_from_helm(text),
            TurnOrigin::User | TurnOrigin::Remote { .. } => {}
        }
        let label: Option<SharedString> = match origin {
            TurnOrigin::Messages => Some("Incoming messages".into()),
            TurnOrigin::Remote { device } => Some(format!("From {device}").into()),
            TurnOrigin::User | TurnOrigin::System => None,
        };
        let view = cx.entity().downgrade();
        let said = (!text.is_empty()).then(|| {
            let issue = text.clone();
            v_flex()
                .id(("message", index))
                .debug_selector(move || format!("message-{index}"))
                .max_w(px(620.))
                .gap_1()
                .px_3p5()
                .py_2p5()
                .rounded_xl()
                .bg(palette::selected())
                .text_sm()
                .text_color(palette::text())
                .when_some(label, |el, label| {
                    el.child(div().text_xs().text_color(palette::muted()).child(label))
                })
                .child(text)
                .context_menu(move |menu, _, _| {
                    let (view, copied, issue) = (view.clone(), issue.clone(), issue.clone());
                    menu.item(
                        PopupMenuItem::new("Copy")
                            .icon(Icon::new(IconName::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Add to the board…")
                            .icon(Icon::new(IconName::ListChecks))
                            .on_click(move |_, _, cx| {
                                let issue = issue.clone();
                                let _ =
                                    view.update(cx, |_, cx| cx.emit(ThreadViewEvent::Issue(issue)));
                            }),
                    )
                })
        });
        // A column, not a row: a row lets the message be wider than a narrow
        // thread, which cuts off its start.
        v_flex()
            .w_full()
            .items_end()
            .gap_2()
            .pt_2()
            .children(attach::render_sent(index, attachments))
            .children(said)
            .into_any_element()
    }

    /// The agent's message, with Copy on its code blocks and Run on the ones
    /// that are commands.
    fn render_reply(
        &self,
        index: usize,
        state: &Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) -> TextView {
        let streaming = self.is_growing(index, cx);
        // The blocks say where they are in this.
        let text = self.markdown.get(&index).map(|cache| cache.marked.clone());
        let text = text.unwrap_or_default();
        let copied = self.copied;
        let view = cx.entity().downgrade();
        self.with_links(TextView::new(state), cx)
            .style(TextViewStyle::default().code_block(
                // Room for the buttons, so they never cover the code.
                StyleRefinement::default().pt(px(36.)),
            ))
            .code_block_actions(move |block, _, cx| {
                let whole = block
                    .span
                    .is_some_and(|span| commands::is_whole(&text, span.start..span.end, streaming));
                let button = (index, block.span.map(|span| span.start));
                h_flex()
                    .gap_1()
                    .font_family(cx.theme().font_family.clone())
                    .child(
                        div()
                            .px_1()
                            .text_xs()
                            .text_color(palette::subtle())
                            .children(block.lang()),
                    )
                    .when(whole || !streaming, |row| {
                        row.children(block_buttons(
                            block,
                            whole,
                            button,
                            copied == Some(button),
                            &view,
                        ))
                    })
            })
    }

    /// Puts `text` on the clipboard and has the button pressed say so.
    fn copy(&mut self, text: String, button: CopyButton, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(button);
        self.copied_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// What the agent thought, folded under one line until it's opened. While
    /// it's still at it, the working indicator opens it and it needs no line
    /// of its own. In an open group it lines up with the tool calls around it.
    fn render_thought(
        &mut self,
        index: usize,
        text: String,
        in_group: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thinking = self.is_thinking(index, cx);
        let expanded = self.is_expanded(index, false);
        let state = expanded.then(|| self.markdown_state(index, &text, cx));
        v_flex()
            .w_full()
            .gap_1()
            .when(in_group && expanded, |el| el.pb_1())
            .children((!thinking).then(|| {
                h_flex()
                    .id(SharedString::from(format!("thought-{index}")))
                    .gap_1()
                    .text_size(px(12.5))
                    .text_color(palette::subtle())
                    .hover(|style| style.text_color(palette::muted()))
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(index, cx)),
                    )
                    .when(in_group, |row| {
                        row.gap_2().px_2().py_1().text_sm().child(
                            icon(items::tool_icon(ToolKind::Think))
                                .with_size(px(14.))
                                .text_color(palette::subtle()),
                        )
                    })
                    .child("Thought")
                    .child(
                        icon(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(px(14.)),
                    )
            }))
            .when_some(state, |el, state| {
                el.child(
                    div()
                        .ml(px(if in_group { 14. } else { 2. }))
                        .pl_3()
                        .border_l_1()
                        .border_color(palette::hairline())
                        .text_xs()
                        .text_color(palette::muted())
                        .child(self.with_links(TextView::new(&state), cx)),
                )
            })
            .into_any_element()
    }

    fn render_tool(
        &mut self,
        index: usize,
        call: ToolCall,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread = self.thread.read(cx);
        let root = thread.root.clone();
        // Whatever its call says: for some agents that was over at once.
        let in_background = thread.background().runs(&call.id);
        let has_diff = call
            .content
            .iter()
            .any(|content| matches!(content, ToolContent::Diff { .. }));
        let expanded = self.is_expanded(index, has_diff || call.status == ToolStatus::Failed);
        let has_body = !call.content.is_empty() || call.raw_input.is_some();

        let status_icon = match call.status {
            _ if in_background => Spinner::new()
                .with_size(px(14.))
                .color(palette::running())
                .into_any_element(),
            ToolStatus::InProgress => Spinner::new().with_size(px(14.)).into_any_element(),
            ToolStatus::Failed => icon(IconName::CircleX)
                .with_size(px(14.))
                .text_color(palette::danger())
                .into_any_element(),
            _ => icon(items::tool_icon(call.kind))
                .with_size(px(14.))
                .text_color(palette::subtle())
                .into_any_element(),
        };
        // Only states worth noticing get a word; a finished call says nothing.
        let status_word = match call.status {
            _ if in_background => Some(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette::running())
                    .child("In the background")
                    .into_any_element(),
            ),
            ToolStatus::Failed | ToolStatus::Cancelled | ToolStatus::Pending => {
                Some(items::tool_status_chip(call.status).into_any_element())
            }
            _ => None,
        };
        let header = h_flex()
            .id(SharedString::from(format!("tool-{index}")))
            .group("tool-row")
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .when(has_body, |el| {
                el.cursor_pointer()
                    .hover(|style| style.bg(palette::hover()))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(index, cx)),
                    )
            })
            .child(status_icon)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(palette::muted())
                    .child(call.title.clone()),
            )
            .children(call.locations.first().map(|location| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(match location.line {
                        Some(line) => format!("{}:{line}", display_path(&location.path, &root)),
                        None => display_path(&location.path, &root),
                    })
            }))
            .children(status_word)
            .child(div().flex_1())
            .children(commands::of_tool(&call).map(|command| {
                // No Run: the agent ran it already, and the row may not
                // show all of it.
                let button = (index, None);
                let copied = self.copied == Some(button);
                div()
                    .flex_shrink_0()
                    .when(!expanded && !copied, |copy| {
                        copy.invisible()
                            .group_hover("tool-row", |style| style.visible())
                    })
                    .child(
                        copy_button(SharedString::from(format!("tool-copy-{index}")), copied)
                            .tooltip("Copy the command")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                // The row under it opens on a click.
                                cx.stop_propagation();
                                this.copy(command.clone(), button, cx);
                            })),
                    )
            }))
            .when(has_body, |el| {
                el.child(
                    div()
                        .when(!expanded, |chevron| {
                            chevron
                                .invisible()
                                .group_hover("tool-row", |style| style.visible())
                        })
                        .child(
                            icon(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .with_size(px(14.))
                            .text_color(palette::subtle()),
                        ),
                )
            });

        let mut body: Vec<AnyElement> = Vec::new();
        if expanded {
            for (content_index, content) in call.content.iter().enumerate() {
                body.push(match content {
                    ToolContent::Text { text } => div()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(TextView::markdown(
                            SharedString::from(format!("tool-{index}-{content_index}")),
                            text.clone(),
                        ))
                        .into_any_element(),
                    ToolContent::Diff {
                        path,
                        old_text,
                        new_text,
                    } => items::diff_block(
                        &display_path(path, &root),
                        old_text.as_deref(),
                        new_text,
                        cx,
                    )
                    .into_any_element(),
                    ToolContent::Terminal { terminal_id } => items::mono_block(
                        format!("Command output is in the agent's terminal ({terminal_id})."),
                        cx,
                    )
                    .into_any_element(),
                    ToolContent::Other { summary } => {
                        items::mono_block(summary.clone(), cx).into_any_element()
                    }
                });
            }
            if call.content.is_empty()
                && let Some(input) = &call.raw_input
            {
                let pretty = serde_json::to_string_pretty(input).unwrap_or_default();
                body.push(items::mono_block(truncate(&pretty, 4000), cx).into_any_element());
            }
        }

        v_flex()
            .w_full()
            .child(header)
            .when(!body.is_empty(), |el| {
                el.child(
                    v_flex()
                        .ml(px(15.))
                        .mt_1()
                        .pl_3()
                        .gap_2()
                        .border_l_1()
                        .border_color(palette::hairline())
                        .children(body),
                )
            })
            .into_any_element()
    }

    /// The row a group of tool calls shows as: what they did, whether any
    /// failed, and while they run, the one under way.
    fn render_tool_group(
        &mut self,
        group: Range<usize>,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thread = self.thread.read(cx);
        let root = thread.root.clone();
        let calls: Vec<&ToolCall> = group
            .clone()
            .filter_map(|index| match thread.transcript.item(index) {
                Some(Item::Tool(call)) => Some(call),
                _ => None,
            })
            .collect();
        let summary = items::tool_group_summary(calls.iter().map(|call| call.kind));
        let failed = calls
            .iter()
            .filter(|call| call.status == ToolStatus::Failed)
            .count();
        let running = calls
            .iter()
            .rev()
            .find(|call| matches!(call.status, ToolStatus::InProgress | ToolStatus::Pending));
        let under_way = running.filter(|_| !open).map(|call| {
            call.locations
                .first()
                .map(|location| display_path(&location.path, &root))
                .unwrap_or_else(|| call.title.clone())
        });
        // The icon of the kind of call it made most.
        let kind = calls
            .iter()
            .map(|call| call.kind)
            .max_by_key(|kind| calls.iter().filter(|call| call.kind == *kind).count())
            .unwrap_or_default();
        let status_icon = if running.is_some() {
            Spinner::new().with_size(px(14.)).into_any_element()
        } else {
            icon(items::tool_icon(kind))
                .with_size(px(14.))
                .text_color(palette::subtle())
                .into_any_element()
        };
        h_flex()
            .id(SharedString::from(format!("tool-group-{}", group.start)))
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .hover(|style| style.bg(palette::hover()))
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_group(group.start, cx)),
            )
            .child(status_icon)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(palette::muted())
                    .child(summary),
            )
            .when(failed > 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(palette::danger())
                        .child(format!("{failed} failed")),
                )
            })
            .children(under_way.map(|label| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(label)
            }))
            .child(div().flex_1())
            .child(
                icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .with_size(px(14.))
                .text_color(palette::subtle()),
            )
            .into_any_element()
    }

    fn render_permission(
        &mut self,
        request: helm_core::PermissionRequest,
        outcome: Option<PermissionOutcome>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let request_id = request.request_id;
        if let Some(PermissionOutcome::Selected {
            automatic: true, ..
        }) = &outcome
        {
            return h_flex()
                .w_full()
                .gap_2()
                .px_2()
                .py_0p5()
                .text_xs()
                .text_color(palette::subtle())
                .child(
                    icon(IconName::ShieldCheck)
                        .with_size(px(14.))
                        .text_color(palette::success()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::muted())
                        .child(request.title.clone()),
                )
                .child("· allowed by Helm")
                .into_any_element();
        }
        let resolved = outcome.as_ref().map(|outcome| match outcome {
            PermissionOutcome::Selected {
                option_id, kind, ..
            } => {
                let name = request
                    .options
                    .iter()
                    .find(|option| &option.id == option_id)
                    .map(|option| option.name.clone())
                    .unwrap_or_else(|| option_id.clone());
                (
                    name,
                    if kind.is_allow() {
                        palette::success()
                    } else {
                        palette::danger()
                    },
                )
            }
            PermissionOutcome::Cancelled => ("Cancelled".to_string(), palette::subtle()),
        });

        // Answered: one quiet line saying what was decided.
        if let Some((label, color)) = resolved {
            let allowed = matches!(
                &outcome,
                Some(PermissionOutcome::Selected { kind, .. }) if kind.is_allow()
            );
            return h_flex()
                .w_full()
                .gap_2()
                .px_2()
                .py_0p5()
                .text_xs()
                .text_color(palette::subtle())
                .child(
                    icon(if allowed {
                        IconName::ShieldCheck
                    } else {
                        IconName::ShieldAlert
                    })
                    .with_size(px(14.))
                    .text_color(color),
                )
                .child(div().flex_shrink_0().text_color(color).child(label))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::muted())
                        .child(request.title.clone()),
                )
                .into_any_element();
        }

        let thread = self.thread.read(cx);
        // On a board, what's always allowed is up to its list, not to a rule
        // of the agent's own that Helm wouldn't see.
        let on_board = thread.issue.is_some();
        let asked = thread
            .ask_note(request_id)
            .map(|(note, rules)| (note.to_string(), rules.to_vec()));
        let (note, rules) = asked.map_or((None, Vec::new()), |(note, rules)| (Some(note), rules));
        let options = request
            .options
            .iter()
            .filter(|option| !(on_board && option.kind == PermissionKind::AllowAlways));
        let always = allow_rule_button(&self.thread, &request, rules, cx);
        let buttons = options.map(|option| {
            let option_id = option.id.clone();
            let button = Button::new(SharedString::from(format!(
                "perm-{request_id}-{}",
                option.id
            )))
            .label(option.name.clone());
            let button = match option.kind {
                PermissionKind::AllowOnce => button.primary(),
                PermissionKind::AllowAlways => button.outline(),
                _ => button.ghost(),
            };
            button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let option_id = option_id.clone();
                this.thread.update(cx, |thread, cx| {
                    thread.respond_permission(request_id, Some(option_id), cx)
                });
            }))
        });

        v_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::attention().opacity(0.5))
            .bg(palette::attention().opacity(0.06))
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(icon(IconName::ShieldAlert).text_color(palette::attention()))
                    .child(
                        div()
                            .flex_1()
                            .text_color(palette::text())
                            .child(request.title.clone()),
                    ),
            )
            .children(note.map(|note| div().text_xs().text_color(palette::subtle()).child(note)))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(buttons)
                    .children(always),
            )
            .into_any_element()
    }

    /// Every way to sign in to the agent, without leaving Helm: the
    /// agent's own methods, its login command in Helm's sign-in terminal,
    /// or an API key kept in the Keychain.
    /// While the thread's agent downloads: what, and that it's a one-off.
    /// It goes once the download is done.
    fn render_installing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let what = self.thread.read(cx).installing()?.to_string();
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .bg(palette::panel())
                .text_sm()
                .child(Spinner::new().with_size(px(14.)).color(palette::running()))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(palette::text())
                        .child(format!("Installing {what}")),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette::subtle())
                        .child("Downloaded once and checked against the registry's checksum"),
                )
                .into_any_element(),
        )
    }

    fn render_sign_in(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = self.thread.read(cx);
        if !thread.needs_sign_in() {
            return None;
        }
        let harness = thread.harness.clone();
        let options = thread.sign_in_options(cx);

        let mut buttons: Vec<AnyElement> = Vec::new();
        let mut first = true;
        let mut style = |button: Button| {
            if std::mem::take(&mut first) {
                button.primary()
            } else {
                button.outline()
            }
        };
        for method in options.agent {
            let method_id = method.id.clone();
            buttons.push(
                style(
                    Button::new(SharedString::from(format!("sign-in-{}", method.id)))
                        .label(method.name.clone())
                        .when_some(method.description.clone(), |button, description| {
                            button.tooltip(description)
                        }),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let method_id = method_id.clone();
                    this.thread
                        .update(cx, |thread, cx| thread.authenticate(method_id, cx));
                }))
                .into_any_element(),
            );
        }
        for method in options.terminal {
            let id = SharedString::from(format!("sign-in-terminal-{}", method.id));
            let label = method.name.clone();
            buttons.push(
                style(
                    Button::new(id)
                        .label(label)
                        .icon(Icon::new(IconName::Terminal)),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let method = method.clone();
                    this.thread
                        .update(cx, |thread, cx| thread.open_login(Some(method), cx));
                }))
                .into_any_element(),
            );
        }
        if let Some(command) = &options.login {
            buttons.push(
                style(
                    Button::new("sign-in-login")
                        .label(login_label(command))
                        .icon(Icon::new(IconName::Terminal)),
                )
                .tooltip(format!("Runs `{}` here, in Helm", command.join(" ")))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.thread
                        .update(cx, |thread, cx| thread.open_login(None, cx));
                }))
                .into_any_element(),
            );
        }
        if options.api_key.is_some() && !self.entering_key {
            buttons.push(
                style(Button::new("sign-in-key").label("Use an API key"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.entering_key = true;
                        this.api_key.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        buttons.push(
            Button::new("sign-in-retry")
                .label("Try again")
                .ghost()
                .tooltip("Signed in some other way? Start the agent again")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.thread
                        .update(cx, |thread, cx| thread.retry_after_sign_in(cx));
                }))
                .into_any_element(),
        );

        let key_row = options
            .api_key
            .filter(|_| self.entering_key)
            .map(|variable| {
                let shown = variable.clone();
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(items::framed_field(&self.api_key))
                            .child(
                                Button::new("sign-in-key-save")
                                    .label("Save and sign in")
                                    .primary()
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            let key = this.api_key.read(cx).value().to_string();
                                            if key.trim().is_empty() {
                                                return;
                                            }
                                            this.api_key.update(cx, |input, cx| {
                                                input.set_value("", window, cx)
                                            });
                                            this.entering_key = false;
                                            let variable = variable.clone();
                                            this.thread.update(cx, |thread, cx| {
                                                thread.use_api_key(variable, key, cx)
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(div().text_xs().text_color(palette::subtle()).child(format!(
                        "Saved in your Keychain and given to {} as {shown}.",
                        harness.name
                    )))
            });

        Some(
            v_flex()
                .w_full()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .border_1()
                .border_color(palette::attention().opacity(0.5))
                .bg(palette::attention().opacity(0.06))
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(palette::text())
                        .child(icon(IconName::CircleUser).text_color(palette::attention()))
                        .child(format!("{} needs you to sign in.", harness.name)),
                )
                .when_some(
                    options.login.as_ref().and(harness.login_note.clone()),
                    |card, note| {
                        card.child(div().text_xs().text_color(palette::muted()).child(note))
                    },
                )
                .child(h_flex().gap_2().flex_wrap().children(buttons))
                .children(key_row)
                .into_any_element(),
        )
    }

    /// The agent's plan while it follows it: the step it's on in one line,
    /// and all of them once that's opened. When the turn ends, the plan stays
    /// with it in the transcript (see [`Self::render_turn_end`]).
    fn render_plan(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = self.thread.read(cx);
        if !PlanLine::shows(thread) {
            return None;
        }
        let steps = self
            .plan_open
            .then(|| plan_steps(&thread.transcript.plan))
            .map(|steps| {
                // Keep the step it's on in view, when there are many.
                let at = plan_step(&thread.transcript.plan);
                if self.plan_at != at {
                    self.plan_at = at;
                    if let Some(at) = at {
                        self.plan_scroll.scroll_to_item(at);
                    }
                }
                steps
                    .id("plan-steps")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .track_scroll(&self.plan_scroll)
                    .px_3()
                    .pb_2()
            });
        Some(
            v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .bg(palette::panel())
                .text_xs()
                .child(
                    h_flex()
                        .id("plan-line")
                        .gap_2()
                        .px_3()
                        .py_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.plan_open = !this.plan_open;
                            this.plan_at = None;
                            cx.notify();
                        }))
                        .child(div().flex_1().min_w_0().child(self.plan_line.clone()))
                        .child(
                            icon(if self.plan_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronUp
                            })
                            .with_size(px(14.))
                            .text_color(palette::subtle()),
                        ),
                )
                .children(steps)
                .into_any_element(),
        )
    }

    /// How a turn ended and how long it took. One that followed a plan says
    /// how far it got, and opens to the steps.
    fn render_turn_end(
        &mut self,
        index: usize,
        end: TurnEnded,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(outcome) = plan_outcome(&end.plan, &end.stop_reason) else {
            return end.render(index);
        };
        let open = self.is_expanded(index, false);
        let finished = end.stop_reason == StopReason::EndTurn && plan_step(&end.plan).is_none();
        let color = end.color();
        let label = match end.took() {
            Some(took) => format!("{outcome} · {took}"),
            None => outcome,
        };
        let usage = end.usage.map(|usage| items::usage_label(&usage));
        v_flex()
            .w_full()
            .pb_3()
            .gap_1p5()
            .text_xs()
            .child(
                h_flex()
                    .id(SharedString::from(format!("turn-end-{index}")))
                    .gap_1p5()
                    .text_color(color)
                    .cursor_pointer()
                    .hover(|style| style.text_color(palette::muted()))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(index, cx)),
                    )
                    .when(finished, |row| {
                        row.child(div().text_color(palette::success()).child("✓"))
                    })
                    .child(label)
                    .child(
                        icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(px(14.)),
                    )
                    .when_some(usage, |row, usage| {
                        row.tooltip(move |window, cx| Tooltip::new(usage.clone()).build(window, cx))
                    }),
            )
            // What went wrong is never folded away.
            .children(end.error.map(|error| div().text_color(color).child(error)))
            .when(open, |el| {
                el.child(
                    plan_steps(&end.plan)
                        .ml(px(2.))
                        .pl_3()
                        .border_l_1()
                        .border_color(palette::hairline()),
                )
            })
            .into_any_element()
    }

    /// The message box, with what the message goes to underneath: the agent,
    /// its model and its settings. They're outside the box so that a message
    /// that grows only makes it taller, and nothing else moves.
    fn render_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        let busy = thread.status.is_busy();
        let draft = thread.is_new();
        let can_send_now = thread.can_send_now();
        let context = thread.transcript.usage.clone();
        let agent = thread.harness.name.clone();
        let placeholder = if draft {
            format!("What should {agent} do?")
        } else if can_send_now {
            "Queue a follow-up, or ⌘⏎ to send it now".to_string()
        } else if busy {
            "Queue a follow-up…".to_string()
        } else {
            format!("Ask {agent} to…")
        };
        if self.placeholder != placeholder {
            self.placeholder = placeholder.clone();
            self.composer.update(cx, |composer, cx| {
                composer.set_placeholder(placeholder, window, cx)
            });
        }
        let empty = self.composer.read(cx).value().trim().is_empty() && self.attached.is_empty();
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        let attached = self.render_attached(cx);
        let send = if busy {
            Button::new("stop")
                .icon(Icon::new(IconName::Square))
                .primary()
                .tooltip("Stop (⌘.)")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx)))
        } else {
            Button::new("send")
                .icon(Icon::new(IconName::ArrowUp))
                .primary()
                .disabled(empty)
                .tooltip("Send (Enter)")
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)))
        };
        let field = div()
            .debug_selector(|| "composer-text".into())
            .flex_1()
            .min_w_0()
            .text_size(px(14.))
            .child(Textarea::new(&self.composer).appearance(false).on_paste({
                let view = cx.entity().downgrade();
                move |item, window, cx| {
                    view.update(cx, |view, cx| view.paste(item, window, cx))
                        .unwrap_or_default()
                }
            }));
        let frame = div()
            .debug_selector(|| "composer-box".into())
            .w_full()
            .rounded(px(14.))
            .border_1()
            .border_color(if focused {
                palette::accent().opacity(0.55)
            } else {
                palette::hairline()
            })
            .bg(palette::panel_raised())
            .children(attached)
            .child(
                h_flex()
                    .w_full()
                    // The buttons stay at the bottom as the text grows.
                    .items_end()
                    .gap_2()
                    // The text box has room of its own: this lines the text
                    // up with what's attached.
                    .pl(px(3.))
                    .pr(px(7.))
                    .py(px(7.))
                    .child(field)
                    .child(
                        h_flex()
                            .debug_selector(|| "composer-buttons".into())
                            .flex_shrink_0()
                            // As tall as one line of text, to be level with it.
                            .h(px(ONE_LINE))
                            .items_center()
                            .gap_1()
                            .child(self.render_attach_button(cx))
                            .child(send),
                    ),
            );

        let under = h_flex()
            .debug_selector(|| "composer-settings".into())
            .w_full()
            // The same with and without the settings, which can come later.
            .h(px(32.))
            .pl(px(3.))
            .items_center()
            .gap_1()
            .child(self.render_agent_control(draft, cx))
            .children(self.render_settings_controls(cx))
            .child(div().flex_1())
            .children(context.and_then(|usage| render_context_ring(&usage)));

        // While the menu is up, it takes the keys that move through and pick
        // from it before the text box sees them.
        div()
            .relative()
            .w_full()
            .capture_action(cx.listener(Self::on_completion_up))
            .capture_action(cx.listener(Self::on_completion_down))
            .capture_action(cx.listener(Self::on_completion_enter))
            .capture_action(cx.listener(Self::on_completion_tab))
            .capture_action(cx.listener(Self::on_completion_escape))
            .child(v_flex().w_full().gap_1().child(frame).child(under))
            .children(self.render_completion(cx))
            .into_any_element()
    }

    /// The agent's tile, which picks the agent: on a new thread it shows the
    /// agent's name too; on a thread with history, switching hands the
    /// conversation to the new agent.
    fn render_agent_control(&self, draft: bool, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        let harness = thread.harness.clone();
        let can_switch = thread.can_switch_agent();
        let tile = items::agent_tile(
            &harness.id,
            &harness.name,
            20.,
            None,
            palette::panel_raised(),
        );
        let entity = self.thread.clone();
        let current = harness.id.clone();
        let tooltip: SharedString = if draft {
            "Choose the agent".into()
        } else {
            format!(
                "{}. Switch agents; the new one carries on this thread",
                harness.name
            )
            .into()
        };
        Button::new("agent-picker")
            .ghost()
            .tooltip(tooltip)
            .child(
                h_flex()
                    .gap(px(6.))
                    .text_sm()
                    .text_color(palette::text())
                    .child(tile)
                    .when(draft, |row| row.child(harness.name.clone()))
                    .child(
                        icon(IconName::ChevronDown)
                            .with_size(px(14.))
                            .text_color(palette::subtle()),
                    ),
            )
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, cx| {
                if !draft {
                    menu = menu.label(if can_switch {
                        "Switch agent: it picks up this thread"
                    } else {
                        "Stop the agent to switch"
                    });
                }
                // Built when it opens, from the agents as they are then.
                for harness in AppState::global(cx).harnesses() {
                    let label = items::harness_label(harness, cx);
                    let entity = entity.clone();
                    let chosen = harness.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(harness.id == current)
                            .disabled(!can_switch && harness.id != current)
                            .on_click(move |_, _, cx| {
                                let chosen = chosen.clone();
                                entity.update(cx, |thread, cx| thread.set_harness(chosen, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The model picker, then one menu for the agent's other settings
    /// (effort, mode and so on).
    fn render_settings_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let thread = self.thread.read(cx);
        let mut controls = Vec::new();
        // The agent's options are on the way (it's starting, or Helm is
        // learning what it offers).
        if thread.config_loading(cx) {
            let label = format!("Loading {}'s settings…", thread.harness.name);
            controls.push(
                div()
                    .id("options-loading")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                    .child(Spinner::new().with_size(px(14.)).color(palette::subtle()))
                    .into_any_element(),
            );
        }
        let mut options: Vec<&ConfigOption> = thread
            .config(cx)
            .iter()
            .filter(|option| matches!(option.kind, ConfigKind::Select { .. }))
            .collect();
        options.sort_by_key(|option| match option.category {
            Some(ConfigCategory::Model) => 0,
            Some(ConfigCategory::ThoughtLevel) => 1,
            Some(ConfigCategory::Mode) => 2,
            _ => 3,
        });
        let (models, others): (Vec<&ConfigOption>, Vec<&ConfigOption>) = options
            .into_iter()
            .partition(|option| option.category == Some(ConfigCategory::Model));
        for option in models {
            let ConfigKind::Select { current, choices } = &option.kind else {
                continue;
            };
            let entity = self.thread.clone();
            let (option_id, current, choices) =
                (option.id.clone(), current.clone(), choices.clone());
            controls.push(
                Button::new(SharedString::from(format!("config-{}", option.id)))
                    .label(option.current_label())
                    .tooltip(option.name.clone())
                    .ghost()
                    .small()
                    .dropdown_caret(true)
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                        choice_items(menu, &entity, &option_id, &current, &choices)
                    })
                    .into_any_element(),
            );
        }
        if !others.is_empty() {
            let entity = self.thread.clone();
            let summary = others
                .iter()
                .map(|option| format!("{}: {}", option.name, option.current_label()))
                .collect::<Vec<_>>()
                .join(" · ");
            let others: Vec<ConfigOption> = others.into_iter().cloned().collect();
            controls.push(
                Button::new("agent-settings")
                    .icon(Icon::new(IconName::SlidersHorizontal))
                    .ghost()
                    .small()
                    .tooltip(summary)
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, window, cx| {
                        for option in &others {
                            let ConfigKind::Select { current, choices } = &option.kind else {
                                continue;
                            };
                            let entity = entity.clone();
                            let (option_id, current, choices) =
                                (option.id.clone(), current.clone(), choices.clone());
                            menu = menu.submenu(
                                format!("{}: {}", option.name, option.current_label()),
                                window,
                                cx,
                                move |menu, _, _| {
                                    choice_items(menu, &entity, &option_id, &current, &choices)
                                },
                            );
                        }
                        menu
                    })
                    .into_any_element(),
            );
        }
        controls
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let thread = self.thread.read(cx);
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .px_8()
            .text_center()
            .child(
                Icon::new(IconName::Sparkles)
                    .size(px(28.))
                    .text_color(palette::subtle()),
            )
            .child(
                div()
                    .text_lg()
                    .text_color(palette::text())
                    .child(format!("What should {} do?", thread.harness.name)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(format!("Working in {}", thread.root.display())),
            )
            .into_any_element()
    }
}

impl Render for ThreadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.thread.read(cx).transcript.is_empty();
        let plan = self.render_plan(cx);
        let installing = self.render_installing(cx);
        let sign_in = self.render_sign_in(cx);
        let queue = self.render_queue(cx);
        let left_running = background::BackgroundList::shows(self.thread.read(cx))
            .then(|| self.background.clone());
        let composer = self.render_composer(window, cx);
        let background = cx.theme().colors.background;

        let view = v_flex()
            .size_full()
            .bg(background)
            .child(if empty {
                self.render_empty(cx)
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        MessageScroller::new(
                            "transcript",
                            self.scroller.clone(),
                            cx.processor(|this, index: usize, window, cx| {
                                this.render_item(index, window, cx)
                            }),
                        )
                        .with_row_style(StyleRefinement::default().px(px(0.)).pb(px(0.)))
                        .size_full(),
                    )
                    .into_any_element()
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .px_6()
                    .pb_2()
                    .pt_2()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(780.))
                            .gap_2()
                            .children(plan)
                            .children(installing)
                            .children(sign_in)
                            .children(left_running)
                            .children(queue)
                            .child(composer),
                    ),
            );
        self.with_file_drop(view, cx)
    }
}

/// How long the indicator keeps saying the same: agents go from one thing to
/// the next several times a second.
const DOING_HOLDS: Duration = Duration::from_millis(2500);

/// That the agent is at work, how long it has been, and what it's doing: one
/// quiet line, in the place and size of the "Worked for" that ends the turn.
/// A view of its own, so that its dot redraws only it (and its clock with it).
struct Working {
    thread: Entity<ThreadModel>,
    /// What it says the agent is doing, and since when.
    says: SharedString,
    said_at: Option<Instant>,
    /// What it says next, once that has been up long enough.
    next: SharedString,
}

impl Working {
    /// Whether the thread's agent is at work on a turn (and not waiting on
    /// the human). An agent still starting after its prompt was stopped
    /// isn't.
    fn shows(thread: &ThreadModel) -> bool {
        matches!(
            thread.status,
            ThreadStatus::Starting | ThreadStatus::Running
        ) && thread.transcript.open_turn().is_some()
    }
}

impl Render for Working {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self
            .said_at
            .is_some_and(|since| since.elapsed() < DOING_HOLDS);
        if self.says != self.next && !held {
            self.says = self.next.clone();
            self.said_at = Some(Instant::now());
        }
        let thread = self.thread.read(cx);
        let (clock, says) = match thread.status {
            ThreadStatus::Starting => (None, format!("Starting {}", thread.harness.name).into()),
            _ => (
                thread.turn_elapsed().map(items::duration_label),
                self.says.clone(),
            ),
        };
        h_flex()
            .gap_2()
            .text_xs()
            .text_color(palette::subtle())
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.))
                    .rounded_full()
                    .bg(palette::accent())
                    .with_animation(
                        "working-dot",
                        Animation::new(Duration::from_secs(2))
                            .repeat()
                            .with_easing(pulsating_between(0.25, 0.8)),
                        |dot, opacity| dot.opacity(opacity),
                    ),
            )
            // First, so that it stays put whatever comes after it.
            .children(clock.map(|clock| div().flex_shrink_0().child(clock)))
            .child(div().min_w_0().truncate().opacity(0.8).child(says))
    }
}

/// The step of its plan that the agent is on, how many there are, and how
/// long it's been at it. A view of its own, as [`Working`] is.
struct PlanLine {
    thread: Entity<ThreadModel>,
}

impl PlanLine {
    /// Whether the agent is on a turn and has a plan for it.
    fn shows(thread: &ThreadModel) -> bool {
        let transcript = &thread.transcript;
        thread.status.is_busy() && transcript.open_turn().is_some() && !transcript.plan.is_empty()
    }
}

impl Render for PlanLine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let thread = self.thread.read(cx);
        let plan = &thread.transcript.plan;
        let total = plan.len();
        let working = thread.status == ThreadStatus::Running;
        let (mark, text, place) = match plan_step(plan) {
            Some(at) => (
                if working {
                    Spinner::new()
                        .with_size(px(14.))
                        .color(palette::running())
                        .into_any_element()
                } else {
                    icon(IconName::ListChecks)
                        .with_size(px(14.))
                        .text_color(palette::subtle())
                        .into_any_element()
                },
                SharedString::from(plan[at].content.clone()),
                format!("step {} of {total}", at + 1),
            ),
            None => (
                div()
                    .text_color(palette::success())
                    .child("✓")
                    .into_any_element(),
                "Every step is done".into(),
                format!("{total} of {total}"),
            ),
        };
        // Its clock stands still while it waits for the human.
        let place = match thread.step_elapsed().filter(|_| working) {
            Some(elapsed) if plan_step(plan).is_some() => {
                format!("{place} · {}", items::duration_label(elapsed))
            }
            _ => place,
        };
        h_flex()
            .gap_2()
            .child(mark)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(palette::text())
                    .child(text),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(palette::subtle())
                    .child(place),
            )
    }
}

/// The rows whose group changed between two groupings of a transcript, so
/// they need measuring again: groups that formed, shrank or went away. A
/// group that only grew at its end needs nothing, since new rows are
/// measured as they come.
fn regrouped_rows(old: &[Range<usize>], new: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    for group in new {
        match old.iter().find(|before| before.start == group.start) {
            Some(before) if before.end <= group.end => {}
            Some(before) => rows.push(group.start..before.end),
            None => rows.push(group.clone()),
        }
    }
    for before in old {
        if !new.iter().any(|group| group.start == before.start) {
            rows.push(before.clone());
        }
    }
    rows
}

/// The groups that took in a row the human had opened or closed by hand.
fn groups_to_open(
    old: &[Range<usize>],
    new: &[Range<usize>],
    toggled: &HashSet<usize>,
) -> Vec<Range<usize>> {
    new.iter()
        .filter(|group| {
            let before = old.iter().find(|before| before.start == group.start);
            let joined = before.map_or(group.start, |before| before.end)..group.end;
            joined.into_iter().any(|index| toggled.contains(&index))
        })
        .cloned()
        .collect()
}

/// A step's row inside an open group, set in under the group's row.
fn in_group(row: AnyElement) -> AnyElement {
    div()
        .ml(px(9.))
        .pl_2()
        .border_l_1()
        .border_color(palette::hairline())
        .child(row)
        .into_any_element()
}

/// The steps of a plan, each with how it stands.
fn plan_steps(plan: &[PlanEntry]) -> Div {
    v_flex().gap_1().children(plan.iter().map(|entry| {
        let (marker, color) = match entry.status {
            PlanStatus::Completed => ("✓", palette::success()),
            PlanStatus::InProgress => ("●", palette::running()),
            PlanStatus::Pending => ("○", palette::subtle()),
        };
        h_flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(12.))
                    .flex_shrink_0()
                    .text_color(color)
                    .child(marker),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(if entry.status == PlanStatus::Completed {
                        palette::subtle()
                    } else {
                        palette::text()
                    })
                    .child(entry.content.clone()),
            )
    }))
}

/// How a turn ended: an [`Item::TurnEnd`].
struct TurnEnded {
    stop_reason: StopReason,
    error: Option<String>,
    duration_ms: Option<u64>,
    usage: Option<helm_core::TurnUsage>,
    plan: Vec<PlanEntry>,
}

impl TurnEnded {
    fn color(&self) -> Hsla {
        match self.stop_reason {
            StopReason::EndTurn | StopReason::Cancelled => palette::subtle(),
            StopReason::Error | StopReason::Refusal => palette::danger(),
            _ => palette::attention(),
        }
    }

    fn took(&self) -> Option<String> {
        let took = std::time::Duration::from_millis(self.duration_ms?);
        Some(items::duration_label(took))
    }

    /// One line, for a turn without a plan.
    fn render(self, index: usize) -> AnyElement {
        let (color, duration) = (self.color(), self.took());
        // A normal finish shows how long the turn took; anything else says
        // why it stopped.
        let label = if self.stop_reason == StopReason::EndTurn {
            duration.map(|duration| format!("Worked for {duration}"))
        } else {
            let mut label = self.stop_reason.label().to_string();
            if let Some(error) = self.error {
                label.push_str(": ");
                label.push_str(&error);
            }
            Some(match duration {
                Some(duration) => format!("{label} · {duration}"),
                None => label,
            })
        };
        let Some(label) = label else {
            return div().into_any_element();
        };
        let usage = self.usage.map(|usage| items::usage_label(&usage));
        h_flex()
            .id(SharedString::from(format!("turn-end-{index}")))
            .pb_3()
            .text_xs()
            .text_color(color)
            .child(label)
            .when_some(usage, |row, usage| {
                row.tooltip(move |window, cx| Tooltip::new(usage.clone()).build(window, cx))
            })
            .into_any_element()
    }
}

/// A select option's choices as menu items, grouped when the agent groups them.
fn choice_items(
    mut menu: PopupMenu,
    entity: &Entity<ThreadModel>,
    option_id: &str,
    current: &str,
    choices: &[helm_core::ConfigChoice],
) -> PopupMenu {
    let mut last_group: Option<String> = None;
    for choice in choices {
        if choice.group != last_group {
            if let Some(group) = &choice.group {
                menu = menu.label(group.clone());
            }
            last_group = choice.group.clone();
        }
        let entity = entity.clone();
        let option_id = option_id.to_string();
        let value = choice.value.clone();
        menu = menu.item(
            PopupMenuItem::new(choice.name.clone())
                .checked(choice.value == current)
                .on_click(move |_, _, cx| {
                    let (option_id, value) = (option_id.clone(), value.clone());
                    entity.update(cx, |thread, cx| thread.choose_config(option_id, value, cx));
                }),
        );
    }
    menu.max_h(px(420.)).scrollable(true)
}

/// How full the agent's context window is, when the agent reports it: a
/// small ring, with the numbers on hover.
fn render_context_ring(usage: &helm_core::Usage) -> Option<AnyElement> {
    if usage.context_size == 0 {
        return None;
    }
    let fraction = (usage.used_tokens as f32 / usage.context_size as f32).clamp(0.0, 1.0);
    let color = if fraction >= 0.9 {
        palette::danger()
    } else if fraction >= 0.75 {
        palette::attention()
    } else {
        palette::running()
    };
    let percent = (fraction * 100.0).round() as u32;
    let mut detail = format!(
        "{percent}% of context used · {} of {} tokens",
        items::compact_tokens(usage.used_tokens),
        items::compact_tokens(usage.context_size)
    );
    if let Some((amount, currency)) = &usage.cost {
        detail.push_str(&format!(" · {amount:.2} {currency}"));
    }
    let track = palette::hairline().opacity(1.0).alpha(0.16);
    Some(
        div()
            .id("context-ring")
            .flex_shrink_0()
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let center = bounds.center();
                        let radius = px(6.);
                        let top = point(center.x, center.y - radius);
                        let bottom = point(center.x, center.y + radius);
                        let mut circle = PathBuilder::stroke(px(2.5));
                        circle.move_to(top);
                        circle.arc_to(point(radius, radius), px(0.), false, true, bottom);
                        circle.arc_to(point(radius, radius), px(0.), false, true, top);
                        if let Ok(path) = circle.build() {
                            window.paint_path(path, track);
                        }
                        if fraction > 0.005 {
                            let angle = fraction.min(0.999) * std::f32::consts::TAU;
                            let end = point(
                                center.x + radius * angle.sin(),
                                center.y - radius * angle.cos(),
                            );
                            let mut arc = PathBuilder::stroke(px(2.5));
                            arc.move_to(top);
                            arc.arc_to(point(radius, radius), px(0.), fraction > 0.5, true, end);
                            if let Ok(path) = arc.build() {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .size(px(16.)),
            )
            .into_any_element(),
    )
}

/// Run, for a command, and Copy. `whole` is false for a block the agent never
/// finished.
fn block_buttons(
    block: &CodeBlock,
    whole: bool,
    button: CopyButton,
    copied: bool,
    view: &WeakEntity<ThreadView>,
) -> Vec<Button> {
    let content = commands::read(block.lang().as_deref(), &block.code());
    let run = Button::new("run")
        .label("Run")
        .icon(Icon::new(IconName::Play))
        .ghost()
        .xsmall();
    let run = match content.run {
        Run::No => None,
        _ if !whole => Some(run.disabled(true).tooltip(commands::CUT_OFF)),
        Run::Refused(why) => Some(run.disabled(true).tooltip(why)),
        Run::Command { text, partly } => {
            let view = view.clone();
            Some(
                run.text_color(palette::muted())
                    .tooltip(if partly {
                        "Run the lines after “$ ” in a terminal in this thread's folder"
                    } else {
                        "Run in a terminal in this thread's folder"
                    })
                    .on_click(move |event, _, cx| {
                        // A double click is one run.
                        if event.click_count() < 2 {
                            let text = text.clone();
                            let _ = view.update(cx, |_, cx| cx.emit(ThreadViewEvent::Run(text)));
                        }
                    }),
            )
        }
    };
    let copy = copy_button("copy", copied)
        .label(if copied { "Copied" } else { "Copy" })
        .tooltip("Copy to the clipboard")
        .on_click({
            let view = view.clone();
            move |_, _, cx| {
                let text = content.copy.clone();
                let _ = view.update(cx, |view, cx| view.copy(text, button, cx));
            }
        });
    run.into_iter().chain([copy]).collect()
}

fn copy_button(id: impl Into<ElementId>, copied: bool) -> Button {
    Button::new(id)
        .icon(Icon::new(if copied {
            IconName::Check
        } else {
            IconName::Copy
        }))
        .ghost()
        .xsmall()
        .text_color(palette::muted())
}

/// The Markdown text an item renders through a cached `TextViewState`.
fn item_markdown(item: Option<&Item>) -> Option<&str> {
    match item? {
        Item::Agent { text, .. } | Item::Thought { text, .. } => Some(text),
        _ => None,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// A turn the Mailroom started: the messages it delivered, as a card.
fn render_incoming(index: usize, messages: Vec<helm_core::swarm::IncomingMessage>) -> AnyElement {
    use helm_core::swarm::{HELM, HUMAN, MessageKind};
    let rows = messages.into_iter().enumerate().map(|(n, message)| {
        let from = match message.from.as_str() {
            HUMAN => "You".to_string(),
            HELM => "Helm".to_string(),
            handle => format!("@{handle}"),
        };
        let note = message.kind != MessageKind::Message;
        v_flex()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if note {
                                palette::muted()
                            } else {
                                palette::text()
                            })
                            .child(from),
                    )
                    .when(note, |row| {
                        row.child(
                            div()
                                .px_1p5()
                                .rounded_md()
                                .bg(palette::base())
                                .text_color(palette::subtle())
                                .child(message.kind.key()),
                        )
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::text())
                    .child(TextView::markdown(
                        SharedString::from(format!("incoming-{index}-{n}")),
                        message.body,
                    )),
            )
    });
    v_flex()
        .w_full()
        .mt_2()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded_lg()
        .border_1()
        .border_color(palette::accent().opacity(0.3))
        .bg(palette::accent().opacity(0.05))
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(palette::accent())
                .child(icon(IconName::MessagesSquare))
                .child("Incoming messages"),
        )
        .children(rows)
        .into_any_element()
}

/// A prompt Helm sent on its own, such as a swarm's kickoff.
fn render_from_helm(text: String) -> AnyElement {
    v_flex()
        .w_full()
        .mt_2()
        .gap_1()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::panel())
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(palette::muted())
                .child(icon(IconName::UsersRound).text_color(palette::accent()))
                .child("From Helm"),
        )
        .child(div().text_sm().text_color(palette::muted()).child(text))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob import brings its own `test` macro.
    use super::attach::tests::open;
    use super::{ThreadViewEvent, groups_to_open, regrouped_rows};
    use crate::app_state::AppState;
    use crate::file_links::Found;
    use gpui_kit::{Bounds, Modifiers, Pixels, TestAppContext, VisualTestContext};
    use gpui_kit::{point, px, size};
    use helm_core::{SlashCommand, StopReason, ThreadEvent, TurnOrigin};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    fn bounds(name: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
        cx.run_until_parked();
        cx.debug_bounds(name).expect(name)
    }

    #[gpui_kit::test]
    fn a_new_thread_has_a_menu_of_commands(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let rows = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let rows = view.completion.as_ref().map(|menu| menu.rows.iter());
                rows.into_iter()
                    .flatten()
                    .map(|row| row.text())
                    .collect::<Vec<_>>()
            })
        };
        cx.simulate_input("/");
        assert_eq!(rows(cx), Vec::<String>::new());
        cx.simulate_keystrokes("backspace");

        let (agent, root) = view.read_with(cx, |view, cx| {
            let thread = view.thread.read(cx);
            (thread.harness.id.clone(), thread.root.clone())
        });
        let commands = ["compact", "review"].map(|name| SlashCommand {
            name: name.into(),
            description: String::new(),
            input_hint: None,
        });
        cx.update(|_, cx| {
            let state = cx.global_mut::<AppState>();
            state.note_commands(&agent, &root, &commands);
        });
        cx.simulate_input("/");
        assert_eq!(rows(cx), ["/compact", "/review"]);
        cx.simulate_input("rev");
        assert_eq!(rows(cx), ["/review"]);
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).value().as_ref() as &str, "/review ");
        });
    }

    #[gpui_kit::test]
    fn a_message_stays_inside_a_narrow_thread(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let long = "The price is wrong. ".repeat(20);
        view.update_in(cx, |view, window, cx| {
            view.add_to_draft(&long, window, cx);
            view.submit(window, cx);
        });
        for width in [px(1200.), px(560.), px(400.)] {
            cx.simulate_resize(size(width, px(700.)));
            let message = bounds("message-0", cx);
            assert!(message.left() >= px(24.), "{message:?} in {width:?}");
            assert!(message.right() <= width - px(24.), "{message:?}");
            assert!(message.size.width <= px(620.), "{message:?}");
        }
    }

    #[gpui_kit::test]
    fn a_file_the_agent_names_opens_with_a_click(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let root = crate::app_state::folder_for_tests();
        std::fs::write(root.join("notes.md"), "- one").unwrap();
        let clicked = Rc::new(RefCell::new(Vec::new()));
        let thread = view.update(cx, |view, cx| {
            let clicked = clicked.clone();
            cx.subscribe(&cx.entity(), move |_, _, event: &ThreadViewEvent, _| {
                if let ThreadViewEvent::Read(found) = event {
                    clicked.borrow_mut().push(found.clone());
                }
            })
            .detach();
            view.thread.clone()
        });
        thread.update(cx, |thread, _| thread.root = root.clone());
        let mut hear = |event: ThreadEvent| {
            thread.update(cx, |thread, cx| thread.hear_for_tests(vec![event], cx));
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let cache = view.markdown.get(&1)?;
                Some(cache.marked.clone())
            })
        };
        let says = |text: &str| ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: text.into(),
        };
        hear(ThreadEvent::UserPrompt {
            turn: 1,
            text: "Write it down".into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        });
        // As it's written, a name is a link once it's all there.
        assert_eq!(hear(says("`notes.m")).unwrap(), "`notes.m");
        assert_eq!(
            hear(says("d:3`, not")).unwrap(),
            "[`notes.md:3`](notes.md:3), not"
        );
        let text = hear(says(" `later.md` or notes.md")).unwrap();
        assert_eq!(
            text,
            "[`notes.md:3`](notes.md:3), not `later.md` or notes.md"
        );
        // What the turn made is there when it ends.
        std::fs::write(root.join("later.md"), "- two").unwrap();
        let text = hear(ThreadEvent::TurnEnded {
            turn: 1,
            stop_reason: StopReason::EndTurn,
            error: None,
        });
        assert_eq!(
            text.unwrap(),
            "[`notes.md:3`](notes.md:3), not [`later.md`](later.md) or [notes.md](notes.md)"
        );

        let state = view.read_with(cx, |view, _| view.markdown[&1].state.clone());
        let at = state.read_with(cx, |state, _| state.bounds()).origin;
        cx.simulate_click(at + point(px(14.), px(10.)), Modifiers::none());
        cx.run_until_parked();
        let found = Found {
            path: root.join("notes.md"),
            line: Some(3),
        };
        assert_eq!(*clicked.borrow(), [found]);
        // Copying takes what's shown, not the links behind it.
        state.update(cx, |state, cx| state.select_all(cx));
        assert_eq!(
            state.read_with(cx, |state, _| state.selected_text()).trim(),
            "notes.md:3, not later.md or notes.md"
        );
    }

    #[gpui_kit::test]
    fn typing_only_makes_the_message_box_taller(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_resize(size(px(560.), px(700.)));
        let mut drawn = |text: &str| {
            view.update_in(cx, |view, window, cx| {
                view.composer
                    .update(cx, |composer, cx| composer.set_value(text, window, cx));
            });
            let around = ["composer-settings", "composer-buttons"].map(|name| bounds(name, cx));
            (
                around,
                bounds("composer-box", cx),
                bounds("composer-text", cx),
            )
        };
        let (around, frame, field) = drawn("");
        assert_eq!(drawn("Look").1, frame, "still one line");
        assert_eq!(around[1].center().y, field.center().y, "level with it");
        let wrapped = "Look at the price in the header. ".repeat(6);
        for text in [wrapped.as_str(), "one\ntwo", "one\ntwo\nthree"] {
            let now = drawn(text);
            assert_eq!(now.0, around, "nothing else moves: {text}");
            assert!(now.1.top() < frame.top(), "it grows: {text}");
            assert_eq!(now.1.bottom(), frame.bottom());
            assert_eq!(now.2.left(), field.left());
            assert_eq!(now.2.size.width, field.size.width, "lines stay as long");
        }
        assert_eq!(drawn("Look").1, frame, "and back");
    }

    #[test]
    // Lists of row ranges, which may hold just one.
    #[allow(clippy::single_range_in_vec_init)]
    fn rows_that_join_or_leave_a_group_are_measured_again() {
        // Growing at the end needs nothing.
        assert!(regrouped_rows(&[2..5], &[2..7]).is_empty());
        // A new group, from a call that stood alone.
        assert_eq!(regrouped_rows(&[], &[2..4]), vec![2..4]);
        // A call in the middle turns out to edit a file: the group shrinks
        // and the rest regroup after it.
        assert_eq!(regrouped_rows(&[2..9], &[2..5, 6..9]), vec![2..9, 6..9]);
        // A group that went away.
        assert_eq!(regrouped_rows(&[2..4], &[]), vec![2..4]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn a_group_that_takes_in_an_opened_row_opens() {
        let opened = HashSet::from([2]);
        // The group forms around it, or grows to take it in.
        assert_eq!(groups_to_open(&[], &[2..5], &opened), vec![2..5]);
        assert_eq!(groups_to_open(&[0..2], &[0..4], &opened), vec![0..4]);
        // It was in there already: the human may have closed the group since.
        assert!(groups_to_open(&[2..5], &[2..7], &opened).is_empty());
        assert!(groups_to_open(&[], &[3..6], &opened).is_empty());
    }
}
