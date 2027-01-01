//! What the agent left running, over the message box: how long each has run,
//! what it prints, and a way to stop it.

use std::io::{Read as _, Seek as _, SeekFrom};

use helm_core::background::{
    BackgroundTask, OUTPUT_KEPT, TaskEnd, TaskKind, keep_end, plain_output,
};
use helm_store::now_ms;

use super::*;

/// Five tasks, then the list scrolls.
const TALLEST: f32 = 148.;

/// About ten lines of output, then it scrolls.
const OUTPUT_TALLEST: f32 = 168.;

/// How often a task's file is read again while its output shows.
const READ_EVERY: Duration = Duration::from_secs(1);

/// The list. A view of its own, so that its spinners and clocks redraw only it.
pub(super) struct BackgroundList {
    thread: Entity<ThreadModel>,
    /// The task whose output shows, and what was last read of its file.
    open: Option<(String, SharedString)>,
    scroll: ScrollHandle,
    /// The output as last drawn.
    drawn: String,
    _reading: Option<Task<()>>,
    _changed: Subscription,
}

impl BackgroundList {
    pub(super) fn new(thread: Entity<ThreadModel>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&thread, |_, _, cx| cx.notify());
        Self {
            thread,
            open: None,
            scroll: ScrollHandle::new(),
            drawn: String::new(),
            _reading: None,
            _changed: changed,
        }
    }

    /// Whether there's anything to list.
    pub(super) fn shows(thread: &ThreadModel) -> bool {
        !thread.background().tasks().is_empty()
    }

    /// Opens the output of a task, or closes it again.
    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        self._reading = None;
        if self.open.take().is_some_and(|(open, _)| open == id) {
            cx.notify();
            return;
        }
        self.open = Some((id.to_string(), SharedString::default()));
        self.drawn.clear();
        self.scroll.scroll_to_bottom();
        self._reading = Some(self.read(id.to_string(), cx));
        cx.notify();
    }

    /// Reads the end of the task's file, again and again while it runs.
    fn read(&self, id: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let task = this.read_with(cx, |this, cx| {
                    let task = this.thread.read(cx).background().get(&id)?;
                    Some((task.output_file.clone()?, task.is_running()))
                });
                // One without a file says itself what it prints.
                let Ok(Some((path, running))) = task else {
                    return;
                };
                let text = cx
                    .background_executor()
                    .spawn(async move { end_of(&path) })
                    .await;
                let shown = this.update(cx, |this, cx| {
                    if let (Some((_, shown)), Some(text)) = (&mut this.open, text)
                        && **shown != *text
                    {
                        *shown = text.into();
                        cx.notify();
                    }
                });
                if shown.is_err() || !running {
                    return;
                }
                cx.background_executor().timer(READ_EVERY).await;
            }
        })
    }

    /// Keeps the newest output in sight, unless the human has scrolled up.
    fn follow(&mut self, text: &str) {
        if self.drawn == text {
            return;
        }
        let under = self.scroll.max_offset().y + self.scroll.offset().y;
        if self.drawn.is_empty() || under < px(8.) {
            self.scroll.scroll_to_bottom();
        }
        self.drawn = text.to_string();
    }

    fn render_task(
        &mut self,
        at: usize,
        task: &BackgroundTask,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = task.id.clone();
        let running = task.is_running();
        let open = self.open.clone().filter(|(open, _)| *open == id);
        let mark = if !running {
            icon(IconName::CircleX)
                .with_size(px(13.))
                .text_color(palette::danger())
                .into_any_element()
        } else if task.paused {
            icon(IconName::Pause)
                .with_size(px(13.))
                .text_color(palette::subtle())
                .into_any_element()
        } else {
            Spinner::new()
                .with_size(px(13.))
                .color(palette::running())
                .into_any_element()
        };
        // A command can be of several lines.
        let name = task.name.split_whitespace().collect::<Vec<_>>().join(" ");
        let whole = match &task.detail {
            Some(detail) => format!("{}\n{detail}", task.name),
            None => task.name.clone(),
        };
        let has_output = task.output_file.is_some() || !task.output.is_empty();
        let output = (has_output || open.is_some()).then(|| {
            let id = id.clone();
            Button::new(("background-output", at))
                .label("Output")
                .icon(Icon::new(if open.is_some() {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                }))
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(&id, cx)))
        });
        let end = match running {
            true => task.can_stop.then(|| {
                let id = id.clone();
                Button::new(("background-stop", at))
                    .label(if task.stopping { "Stopping…" } else { "Stop" })
                    .ghost()
                    .xsmall()
                    .disabled(task.stopping)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.thread
                            .update(cx, |thread, cx| thread.stop_task(&id, cx));
                    }))
            }),
            false => Some(
                Button::new(("background-dismiss", at))
                    .icon(Icon::new(IconName::Close))
                    .ghost()
                    .xsmall()
                    .tooltip("Dismiss")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.thread
                            .update(cx, |thread, cx| thread.dismiss_task(&id, cx));
                    })),
            ),
        };
        let shown = open.map(|(_, read)| {
            let text = match &task.output_file {
                Some(_) => read.to_string(),
                None => plain_output(&task.output),
            };
            let text = text.trim_end();
            self.follow(text);
            div()
                .id(("background-text", at))
                .track_scroll(&self.scroll)
                .mx_3()
                .mb_2()
                .max_h(px(OUTPUT_TALLEST))
                .overflow_y_scroll()
                .child(items::mono_block(
                    if text.is_empty() {
                        "Nothing printed yet.".to_string()
                    } else {
                        text.to_string()
                    },
                    cx,
                ))
        });
        v_flex()
            .child(
                h_flex()
                    .h(px(28.))
                    .flex_shrink_0()
                    .gap_2()
                    .pl_3()
                    .pr_2()
                    .child(div().flex_shrink_0().child(mark))
                    .child(
                        div()
                            .id(("background-name", at))
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(name)
                            .tooltip(move |window, cx| {
                                Tooltip::new(whole.clone()).build(window, cx)
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(how_long(task, now_ms())),
                    )
                    .child(div().flex_1())
                    .children(output)
                    .children(end),
            )
            .children(shown)
            .into_any_element()
    }
}

impl Render for BackgroundList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tasks = self.thread.read(cx).background().tasks().to_vec();
        let rows: Vec<AnyElement> = tasks
            .iter()
            .enumerate()
            .map(|(at, task)| self.render_task(at, task, cx))
            .collect();
        v_flex()
            .debug_selector(|| "background".into())
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel())
            .child(
                h_flex()
                    .gap_1()
                    .px_3()
                    .pt_1p5()
                    .text_xs()
                    .text_color(palette::muted())
                    .child(title(&tasks)),
            )
            .child(
                v_flex()
                    .id("background-tasks")
                    // Its output has a height of its own.
                    .when(self.open.is_none(), |list| list.max_h(px(TALLEST)))
                    .overflow_y_scroll()
                    .pb_1()
                    .children(rows),
            )
    }
}

/// What the list is of.
fn title(tasks: &[BackgroundTask]) -> String {
    let running = tasks
        .iter()
        .filter(|task| task.is_running() && task.kind != TaskKind::Turn)
        .count();
    let own = tasks
        .iter()
        .any(|task| task.is_running() && task.kind == TaskKind::Turn);
    match running {
        0 if own => "Working by itself".into(),
        0 => "Ran in the background".into(),
        1 => "Running in the background".into(),
        _ => format!("{running} running in the background"),
    }
}

/// How long it has run, or how it went.
fn how_long(task: &BackgroundTask, now: i64) -> String {
    let ran = items::duration_label(Duration::from_millis(task.ran_ms(now) as u64));
    match (task.end, task.paused) {
        (Some(TaskEnd::Failed), _) => format!("Failed after {ran}"),
        (None, true) => format!("Paused · {ran}"),
        _ => ran,
    }
}

/// The end of what's in a file, ready to show. `None` when it isn't there, or
/// isn't a file. Blocking.
fn end_of(path: &Path) -> Option<String> {
    // Not a pipe, which would wait for someone to write.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    // A little more, so that the cut is at the start of a line.
    let from = length.saturating_sub(OUTPUT_KEPT as u64 + 512);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(2 * OUTPUT_KEPT as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let mut text = plain_output(&String::from_utf8_lossy(&bytes));
    keep_end(&mut text, OUTPUT_KEPT);
    Some(text)
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use helm_acp::{AgentCommand, AgentHandle, AgentOutput};
    use helm_core::background::{BackgroundEvent, BackgroundTask, OUTPUT_KEPT, TaskEnd, TaskKind};

    use super::super::attach::tests::open;
    use super::{READ_EVERY, end_of, how_long, title};

    fn task(id: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            name: format!("npm run\n  {id}"),
            tool_call: Some(format!("call-{id}")),
            can_stop: true,
            ..BackgroundTask::default()
        }
    }

    #[gpui_kit::test]
    fn what_was_left_running_shows_until_it_ends(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let (handle, sent) = AgentHandle::channel(0);
        let thread = view.read_with(cx, |view, _| view.thread.clone());
        thread.update(cx, |thread, cx| thread.connect_for_tests(handle, cx));
        let say = |event, cx: &mut gpui_kit::VisualTestContext| {
            thread.update(cx, |thread, cx| {
                thread.output_for_tests(AgentOutput::Background(event), cx)
            });
            cx.run_until_parked();
        };
        assert!(cx.debug_bounds("background").is_none());

        say(BackgroundEvent::Started(task("dev")), cx);
        let one = cx.debug_bounds("background").expect("it shows");
        let box_top = cx.debug_bounds("composer-box").unwrap().top();
        assert!(one.bottom() <= box_top, "over the message box");
        say(BackgroundEvent::Started(task("build")), cx);
        let two = cx.debug_bounds("background").unwrap();
        assert!(two.size.height > one.size.height);

        thread.update(cx, |thread, cx| thread.stop_task("dev", cx));
        assert!(matches!(sent.try_recv(), Ok(AgentCommand::StopTask { id }) if id == "dev"));
        // Asked for once.
        thread.update(cx, |thread, cx| thread.stop_task("dev", cx));
        assert!(sent.is_empty());

        for (id, end) in [("dev", TaskEnd::Stopped), ("build", TaskEnd::Completed)] {
            let id = id.into();
            say(
                BackgroundEvent::Ended {
                    id,
                    end,
                    summary: None,
                },
                cx,
            );
        }
        assert!(cx.debug_bounds("background").is_none());
    }

    #[gpui_kit::test]
    fn its_output_is_read_while_it_shows(cx: &mut TestAppContext) {
        let place = tempfile::tempdir().unwrap();
        let file = place.path().join("dev.output");
        std::fs::write(&file, "\u{1b}[32mlistening\u{1b}[0m\n").unwrap();
        let (view, cx) = open(cx);
        let (handle, _sent) = AgentHandle::channel(0);
        let thread = view.read_with(cx, |view, _| view.thread.clone());
        let mut dev = task("dev");
        dev.output_file = Some(file.clone());
        thread.update(cx, |thread, cx| {
            thread.connect_for_tests(handle, cx);
            thread.output_for_tests(AgentOutput::Background(BackgroundEvent::Started(dev)), cx);
        });
        let list = view.read_with(cx, |view, _| view.background.clone());
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            list.read_with(cx, |list, _| {
                list.open.as_ref().map(|(_, text)| text.to_string())
            })
        };
        list.update(cx, |list, cx| list.toggle("dev", cx));
        cx.run_until_parked();
        assert_eq!(shown(cx).as_deref(), Some("listening\n"));

        std::fs::write(&file, "listening\nGET /\n").unwrap();
        cx.executor().advance_clock(READ_EVERY * 2);
        cx.run_until_parked();
        assert_eq!(shown(cx).as_deref(), Some("listening\nGET /\n"));

        list.update(cx, |list, cx| list.toggle("dev", cx));
        assert_eq!(shown(cx), None);
    }

    #[test]
    fn says_what_runs_and_for_how_long() {
        let running = task("dev");
        let turn = BackgroundTask {
            kind: TaskKind::Turn,
            ..task("turn")
        };
        let failed = BackgroundTask {
            end: Some(TaskEnd::Failed),
            ended_at: Some(61_000),
            ..task("build")
        };
        let titled = |tasks: &[&BackgroundTask]| {
            title(&tasks.iter().map(|task| (*task).clone()).collect::<Vec<_>>())
        };
        assert_eq!(titled(&[&running]), "Running in the background");
        assert_eq!(
            titled(&[&running, &turn, &running]),
            "2 running in the background"
        );
        assert_eq!(titled(&[&turn]), "Working by itself");
        assert_eq!(titled(&[&failed]), "Ran in the background");

        assert_eq!(how_long(&running, 5_000), "5s");
        assert_eq!(how_long(&failed, 999_000), "Failed after 1m 1s");
        let paused = BackgroundTask {
            paused: true,
            ..running
        };
        assert_eq!(how_long(&paused, 5_000), "Paused · 5s");
    }

    #[test]
    fn only_the_end_of_a_file_is_read() {
        let place = tempfile::tempdir().unwrap();
        let file = place.path().join("long.output");
        let lines: String = (0..50_000).map(|line| format!("line {line}\n")).collect();
        std::fs::write(&file, &lines).unwrap();
        let end = end_of(&file).unwrap();
        assert!(end.len() <= OUTPUT_KEPT);
        assert!(end.starts_with("line ") && end.ends_with("line 49999\n"));
        assert_eq!(end_of(place.path()), None);
        assert_eq!(end_of(&place.path().join("none")), None);
    }
}
