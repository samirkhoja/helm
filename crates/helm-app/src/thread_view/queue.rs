//! The messages that wait for the agent, over the message box: what they
//! wait for, and ways to send them sooner, change them or drop them.

use super::*;
use crate::attachments;
use crate::thread::Prompt;

/// Four messages, then the list scrolls.
const TALLEST: f32 = 120.;

/// The most of a message its tooltip shows.
const TOOLTIP_CHARS: usize = 600;

impl ThreadView {
    pub(super) fn render_queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = self.thread.read(cx);
        let count = thread.queued_count();
        let first = thread.queued().next()?;
        let agent = thread.harness.name.clone();
        let (them, held) = (if count == 1 { "it" } else { "them" }, thread.holds_queue());
        let can_send_now = thread.can_send_now() && !thread.is_interrupting();
        let can_interrupt = thread.can_interrupt() && !thread.is_interrupting() && !held;

        let send = held.then(|| {
            Button::new("queue-send")
                .label("Send")
                .primary()
                .xsmall()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.thread
                        .update(cx, |thread, cx| thread.release_queue(cx));
                }))
        });
        let interrupt = can_interrupt.then(|| {
            Button::new("queue-interrupt")
                .label("Interrupt")
                .ghost()
                .xsmall()
                .tooltip(format!("Stop {agent} and send {them} in its place"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.thread.update(cx, |thread, cx| thread.interrupt(cx));
                }))
        });
        let waiting = first.shares_turn() && thread.queued().any(|prompt| !prompt.sending);
        let send_now = (can_send_now && waiting).then(|| {
            Button::new("queue-send-now")
                .label(if count == 1 {
                    "Send now"
                } else {
                    "Send all now"
                })
                .outline()
                .xsmall()
                .tooltip(format!(
                    "{agent} reads {them} at its next step, without stopping"
                ))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.thread
                        .update(cx, |thread, cx| thread.send_now(None, cx));
                }))
        });
        let line = queue_line(thread);
        // With one, the button over it does the same.
        let each_now = can_send_now && count > 1;
        let prompts: Vec<Prompt> = thread.queued().cloned().collect();
        let rows: Vec<AnyElement> = prompts
            .iter()
            .map(|prompt| self.render_queued(prompt, each_now, cx))
            .collect();

        Some(
            v_flex()
                .debug_selector(|| "queue".into())
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .bg(palette::panel())
                .child(
                    h_flex()
                        .gap_1()
                        .pl_3()
                        .pr_2()
                        .py_1p5()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(
                            icon(IconName::Clock)
                                .with_size(px(13.))
                                .text_color(palette::subtle()),
                        )
                        .child(div().flex_1().min_w_0().pl_1().truncate().child(line))
                        .children(interrupt)
                        .children(send_now)
                        .children(send),
                )
                .child(
                    v_flex()
                        .id("queued")
                        .max_h(px(TALLEST))
                        .overflow_y_scroll()
                        .pb_1()
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn render_queued(
        &self,
        prompt: &Prompt,
        can_send_now: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = prompt.id;
        let action = |name: &'static str, icon_name: IconName, tip: &'static str| {
            Button::new((name, id as usize))
                .icon(Icon::new(icon_name))
                .ghost()
                .xsmall()
                .tooltip(tip)
        };
        let human = prompt.origin.is_human();
        let actions = (human && !prompt.sending).then(|| {
            h_flex()
                .flex_shrink_0()
                .when(can_send_now && prompt.shares_turn(), |row| {
                    row.child(
                        action("queued-now", IconName::ArrowUp, "Send only this one now").on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.thread
                                    .update(cx, |thread, cx| thread.send_now(Some(id), cx));
                            }),
                        ),
                    )
                })
                .child(
                    action("queued-edit", IconName::Pencil, "Edit").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| this.edit_queued(id, window, cx),
                    )),
                )
                .child(action("queued-remove", IconName::Close, "Remove").on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_queued(id, cx)),
                ))
        });
        let sending = prompt.sending.then(|| {
            h_flex()
                .flex_shrink_0()
                .gap_1p5()
                .pr_1()
                .text_xs()
                .text_color(palette::subtle())
                .child(Spinner::new().with_size(px(12.)).color(palette::running()))
                .child("Sending…")
        });
        let (text, whole) = summary(prompt);
        let files = prompt.attachments.len();
        h_flex()
            .h(px(28.))
            .flex_shrink_0()
            .gap_2()
            .pl_3()
            .pr_2()
            .child(
                div()
                    .id(("queued-text", id as usize))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(if human {
                        palette::text()
                    } else {
                        palette::muted()
                    })
                    .child(text)
                    .when_some(whole, |el, whole| {
                        el.tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
                    }),
            )
            // Without a word, the text names them.
            .when(files > 0 && !prompt.text.is_empty(), |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_0p5()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(icon(IconName::Paperclip).with_size(px(12.)))
                        .child(files.to_string()),
                )
            })
            .children(sending)
            .children(actions)
            .into_any_element()
    }

    /// Puts a queued message back in the message box, ahead of any draft.
    fn edit_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let taken = self
            .thread
            .update(cx, |thread, cx| thread.take_queued(id, cx));
        let Some(prompt) = taken else {
            return;
        };
        self.attached.put_back(prompt.attachments);
        self.composer.update(cx, |composer, cx| {
            let draft = composer.value().trim().to_string();
            let text = match (prompt.text.is_empty(), draft.is_empty()) {
                (_, true) => prompt.text,
                (true, _) => draft,
                _ => format!("{}\n\n{draft}", prompt.text),
            };
            composer.set_value(text, window, cx);
            composer.focus(window, cx);
        });
        cx.on_next_frame(window, |_, _, cx| cx.notify());
    }

    fn remove_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        let removed = self
            .thread
            .update(cx, |thread, cx| thread.take_queued(id, cx));
        for attachment in removed.into_iter().flat_map(|prompt| prompt.attachments) {
            attachments::discard(&attachment);
        }
    }
}

/// How many messages wait, and for what.
fn queue_line(thread: &ThreadModel) -> String {
    let count = thread.queued_count();
    let agent = &thread.harness.name;
    let messages = match count {
        1 => "1 message".to_string(),
        _ => format!("{count} messages"),
    };
    if thread.holds_queue() {
        return format!("{messages} not sent");
    }
    if thread.is_interrupting() {
        return format!("Stopping {agent}…");
    }
    let go = if count == 1 {
        "goes"
    } else if thread.queued().all(Prompt::shares_turn) {
        "go together"
    } else {
        "go"
    };
    let when = match thread.status {
        ThreadStatus::NeedsSignIn => "once you've signed in".to_string(),
        _ if thread.can_interrupt() => format!("when {agent} finishes"),
        _ => format!("once {agent} has started"),
    };
    format!("{messages} {go} {when}")
}

/// A message in one line, and more of it when that isn't all.
fn summary(prompt: &Prompt) -> (SharedString, Option<SharedString>) {
    match prompt.origin {
        TurnOrigin::Messages => return ("Messages from the swarm".into(), None),
        TurnOrigin::System => return ("A note from Helm".into(), None),
        TurnOrigin::User | TurnOrigin::Remote { .. } => {}
    }
    if prompt.text.is_empty() {
        let names = prompt.attachments.iter().map(|file| file.name.as_str());
        return (names.collect::<Vec<_>>().join(", ").into(), None);
    }
    let line = prompt.text.split_whitespace().collect::<Vec<_>>().join(" ");
    (
        truncate(&line, 200).into(),
        Some(truncate(&prompt.text, TOOLTIP_CHARS).into()),
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Entity, TestAppContext, VisualTestContext, px, size};
    use helm_acp::{AgentCommand, AgentHandle};

    use super::super::attach::tests::open;
    use super::super::{ThreadStatus, ThreadView};
    use super::queue_line;

    /// The agent works on a first message, and takes more if `steers`.
    fn working(
        view: &Entity<ThreadView>,
        steers: bool,
        cx: &mut VisualTestContext,
    ) -> async_channel::Receiver<AgentCommand> {
        let (handle, sent) = AgentHandle::channel(0);
        view.update(cx, |view, cx| {
            view.thread
                .update(cx, |thread, cx| thread.work_for_tests(handle, steers, cx))
        });
        cx.run_until_parked();
        assert!(matches!(sent.try_recv(), Ok(AgentCommand::Prompt { .. })));
        sent
    }

    fn type_and_press(text: &str, keys: &str, cx: &mut VisualTestContext) {
        cx.simulate_input(text);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    fn queue(view: &Entity<ThreadView>, cx: &mut VisualTestContext) -> (Vec<String>, String) {
        view.read_with(cx, |view, cx| {
            let thread = view.thread.read(cx);
            let texts = thread.queued().map(|prompt| prompt.text.clone()).collect();
            (texts, queue_line(thread))
        })
    }

    #[gpui_kit::test]
    fn what_waits_shows_over_the_message_box(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_resize(size(px(560.), px(700.)));
        let sent = working(&view, true, cx);
        assert!(cx.debug_bounds("queue").is_none());
        let before = cx.debug_bounds("composer-box").unwrap();

        type_and_press("the tests too", "enter", cx);
        let one = cx.debug_bounds("queue").expect("it shows");
        assert_eq!(queue(&view, cx).1, "1 message goes when fake finishes");
        type_and_press("/compact", "enter", cx);
        assert_eq!(queue(&view, cx).1, "2 messages go when fake finishes");
        type_and_press("and the README", "enter", cx);
        assert!(sent.is_empty());
        let three = cx.debug_bounds("queue").unwrap();
        assert!(three.size.height > one.size.height);
        assert_eq!(three.bottom(), one.bottom());
        assert_eq!(
            cx.debug_bounds("composer-box").unwrap(),
            before,
            "the message box stays put"
        );
        // Many scroll, rather than push the conversation out.
        for n in 0..12 {
            type_and_press(&format!("more {n}"), "enter", cx);
        }
        assert!(cx.debug_bounds("queue").unwrap().size.height < px(170.));
    }

    #[gpui_kit::test]
    fn a_waiting_message_can_be_changed_or_dropped(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        working(&view, false, cx);
        for text in ["one", "two"] {
            type_and_press(text, "enter", cx);
        }
        assert_eq!(
            queue(&view, cx).1,
            "2 messages go together when fake finishes"
        );
        cx.simulate_input("a draft");
        let ids: Vec<u64> = view.read_with(cx, |view, cx| {
            view.thread.read(cx).queued().map(|p| p.id).collect()
        });
        view.update_in(cx, |view, window, cx| view.edit_queued(ids[0], window, cx));
        view.read_with(cx, |view, cx| {
            let text = view.composer.read(cx).value().to_string();
            assert_eq!(text, "one\n\na draft", "without losing the draft");
        });
        assert_eq!(queue(&view, cx).0, ["two"]);
        view.update(cx, |view, cx| view.remove_queued(ids[1], cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("queue").is_none());
        // Stopping keeps what waits, and says it hasn't gone.
        cx.simulate_keystrokes("enter");
        view.update(cx, |view, cx| view.stop(cx));
        assert_eq!(queue(&view, cx).1, "1 message not sent");
    }

    #[gpui_kit::test]
    fn command_enter_sends_into_the_turn_under_way(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let sent = working(&view, true, cx);
        // With no turn under way it's an ordinary message.
        view.update(cx, |view, cx| {
            view.thread
                .update(cx, |thread, _| thread.status = ThreadStatus::Idle)
        });
        type_and_press("hello", "secondary-enter", cx);
        assert!(matches!(sent.try_recv(), Ok(AgentCommand::Prompt { .. })));

        type_and_press("later", "enter", cx);
        assert!(sent.is_empty());
        let now = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            match sent.try_recv() {
                Ok(AgentCommand::Steer { messages, .. }) => messages
                    .into_iter()
                    .map(|message| message.text)
                    .collect::<Vec<_>>(),
                other => panic!("expected a message for the turn: {other:?}"),
            }
        };
        type_and_press("now", "secondary-enter", cx);
        assert_eq!(now(cx), ["now"], "only what was typed");
        // With nothing typed, it's what waits.
        cx.simulate_keystrokes("secondary-enter");
        assert_eq!(now(cx), ["later"]);
    }
}
