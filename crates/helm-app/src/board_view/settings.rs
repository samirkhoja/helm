//! What a board runs on: its agents, the commands they may run, and how much
//! it does in a day.

use helm_core::ProjectId;
use helm_core::board::{MAX_SEATS, Seat};
use helm_core::swarm::DEFAULT_HANDLES;

use super::agent::Slot;
use super::*;

/// The most issues a board can start in a day.
const MOST_PER_DAY: u32 = 50;

impl BoardView {
    pub(super) fn set<R>(&mut self, cx: &mut Context<Self>, set: impl FnOnce(&mut Board) -> R) {
        let project: ProjectId = self.project;
        self.boards.update(cx, |boards, cx| {
            boards.change(project, cx, |board| {
                set(board);
                // One more seat, or a higher limit, may let something start.
                ((), vec![helm_core::board::BoardEffect::Fill])
            })
        });
        cx.notify();
    }

    fn add_seat(&mut self, cx: &mut Context<Self>) {
        let harness = AppState::global(cx).default_harness().id;
        self.set(cx, |board| {
            let seats = &mut board.settings.seats;
            let free = DEFAULT_HANDLES
                .iter()
                .find(|handle| !seats.iter().any(|seat| seat.handle == **handle));
            if let Some(handle) = free
                && seats.len() < MAX_SEATS
            {
                // Like the one before.
                let like = seats.last().cloned();
                seats.push(Seat {
                    handle: handle.to_string(),
                    harness: like.as_ref().map_or(harness, |seat| seat.harness.clone()),
                    model: like.as_ref().and_then(|seat| seat.model.clone()),
                    reasoning: like.and_then(|seat| seat.reasoning),
                });
            }
        });
    }

    fn allow_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rule = self.command.read(cx).value().to_string();
        if rule.trim().is_empty() {
            return;
        }
        self.set(cx, |board| board.allow_command(&rule));
        self.command
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub(super) fn render_settings(&self, board: &Board, cx: &mut Context<Self>) -> AnyElement {
        let settings = &board.settings;
        let seats: Vec<AnyElement> = settings
            .seats
            .iter()
            .enumerate()
            .map(|(at, seat)| self.render_seat(at, seat, settings.seats.len(), cx))
            .collect();
        let suggested: Vec<String> = self
            .suggested
            .iter()
            .filter(|command| !settings.commands.contains(command))
            .cloned()
            .collect();
        let per_day = settings.per_day;
        let body = v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Agents"))
                    .child(small(
                        "Each takes one issue at a time, in a session, folder and branch of its \
                         own. One that waits costs nothing. An issue can ask for another agent \
                         or model.",
                    ))
                    .children(seats)
                    .when(settings.seats.len() < MAX_SEATS, |list| {
                        list.child(
                            h_flex().child(
                                Button::new("seat-add")
                                    .label("Add agent")
                                    .icon(Icon::new(IconName::Plus))
                                    .ghost()
                                    .small()
                                    .on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.add_seat(cx)
                                        }),
                                    ),
                            ),
                        )
                    }),
            )
            .child(self.render_permission(settings.auto, cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Commands they may run without asking"))
                    .child(small(if settings.auto {
                        "With Auto this is for what they do ask about: anything that starts with \
                         one of these then runs by itself, inside the issue's folder."
                    } else {
                        "Anything that starts with one of these runs by itself, inside the \
                         issue's folder. Pushing, publishing, credentials and deleting elsewhere \
                         always ask you."
                    }))
                    .children(settings.commands.iter().enumerate().map(|(at, command)| {
                        h_flex()
                            .gap_2()
                            .pl_2p5()
                            .pr_1()
                            .py_0p5()
                            .rounded_md()
                            .bg(palette::panel_raised())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(palette::text())
                                    .child(command.clone()),
                            )
                            .child(
                                Button::new(("command-remove", at))
                                    .icon(Icon::new(IconName::Close))
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Ask again")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set(cx, |board| {
                                            board.settings.commands.remove(at);
                                        })
                                    })),
                            )
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .capture_key_down(cx.listener(
                                |this, event: &KeyDownEvent, window, cx| {
                                    if event.keystroke.key == "enter" {
                                        this.allow_typed(window, cx);
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .child(framed(Input::new(&self.command).appearance(false)))
                            .child(
                                Button::new("command-add")
                                    .label("Allow")
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.allow_typed(window, cx)
                                    })),
                            ),
                    )
                    .when(!suggested.is_empty(), |list| {
                        list.child(small("For this project:")).child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .children(suggested.into_iter().map(|command| {
                                    let rule = command.clone();
                                    Button::new(SharedString::from(format!("allow-{command}")))
                                        .label(command)
                                        .icon(Icon::new(IconName::Plus))
                                        .outline()
                                        .xsmall()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.set(cx, |board| board.allow_command(&rule))
                                            },
                                        ))
                                })),
                        )
                    }),
            )
            .when(!settings.ask_me.is_empty(), |body| {
                body.child(
                    v_flex()
                        .gap_2()
                        .child(heading("Commands you want to be asked about each time"))
                        .children(settings.ask_me.iter().enumerate().map(|(at, command)| {
                            h_flex()
                                .gap_2()
                                .pl_2p5()
                                .pr_1()
                                .py_0p5()
                                .rounded_md()
                                .bg(palette::panel_raised())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(palette::text())
                                        .child(command.clone()),
                                )
                                .child(
                                    Button::new(("ask-me-remove", at))
                                        .icon(Icon::new(IconName::Close))
                                        .ghost()
                                        .xsmall()
                                        .tooltip("Stop asking me each time")
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.set(cx, |board| {
                                                    board.settings.ask_me.remove(at);
                                                })
                                            },
                                        )),
                                )
                        })),
                )
            })
            .when(self.can_delegate(cx), |body| {
                let on = self.has_cto(board, cx);
                body.child(
                    v_flex()
                        .gap_2()
                        .child(heading("Delegate"))
                        .child(
                            Switch::new("board-cto-here")
                                .checked(on)
                                .label("Decide for me on this board")
                                .on_click(
                                    cx.listener(|this, on: &bool, _, cx| this.delegate(*on, cx)),
                                ),
                        )
                        .child(small(if on {
                            "Questions, commands they have to ask about and reviews of finished \
                             work are decided for you first. You still merge."
                        } else {
                            "When an agent asks, you decide, and see what you'd likely pick."
                        })),
                )
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Issues started in a day, at most"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("day-fewer")
                                    .icon(Icon::new(IconName::Minus))
                                    .ghost()
                                    .xsmall()
                                    .disabled(per_day <= 1)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.set(cx, |board| {
                                            let most = &mut board.settings.per_day;
                                            *most = most.saturating_sub(1).max(1);
                                        })
                                    })),
                            )
                            .child(
                                div()
                                    .w(px(26.))
                                    .text_center()
                                    .text_sm()
                                    .text_color(palette::text())
                                    .child(per_day.to_string()),
                            )
                            .child(
                                Button::new("day-more")
                                    .icon(Icon::new(IconName::Plus))
                                    .ghost()
                                    .xsmall()
                                    .disabled(per_day >= MOST_PER_DAY)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.set(cx, |board| {
                                            let most = &mut board.settings.per_day;
                                            *most = (*most + 1).min(MOST_PER_DAY);
                                        })
                                    })),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Good to know"))
                    .child(small(
                        "An allowed command isn't boxed in: running the tests runs the project's \
                         code, with your permissions.",
                    ))
                    .child(small(
                        "Codex runs what it can in a sandbox of its own, without a network, and \
                         asks for the rest. A command that your own Claude Code or Codex settings \
                         already allow isn't asked about.",
                    )),
            );
        self.side_frame("Agents, commands and limits", body, cx)
    }

    /// Who decides whether a command is safe: Helm's list, or each agent.
    fn render_permission(&self, auto: bool, cx: &mut Context<Self>) -> Div {
        let choice = |id: &'static str,
                      name: &'static str,
                      about: &'static str,
                      sets: bool,
                      cx: &mut Context<Self>| {
            let on = auto == sets;
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(if on {
                    palette::accent().opacity(0.6)
                } else {
                    palette::hairline()
                })
                .when(on, |card| card.bg(palette::panel_raised()))
                .cursor_pointer()
                .hover(|style| style.bg(palette::hover()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set(cx, |board| board.settings.auto = sets)
                }))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text())
                        .child(name),
                )
                .child(small(about))
        };
        v_flex()
            .gap_2()
            .child(heading("Permission"))
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(choice(
                        "board-ask",
                        "Ask first",
                        "They ask before running anything that isn't on the list below.",
                        false,
                        cx,
                    ))
                    .child(choice(
                        "board-auto-on",
                        "Auto",
                        "Each agent decides which commands are safe, and asks about the rest.",
                        true,
                        cx,
                    )),
            )
            .when(auto, |part| {
                part.child(small(
                    "Helm only sees what they ask about, so what's always yours, such as \
                     credentials, then rests on their judgement. Git still can't push from \
                     there, and you still merge. Issues from GitHub always ask first.",
                ))
            })
    }

    fn render_seat(
        &self,
        at: usize,
        seat: &Seat,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let remove = (count > 1).then(|| {
            Button::new(("seat-remove", at))
                .icon(Icon::new(IconName::Close))
                .ghost()
                .small()
                .tooltip("Remove. An issue it's working on is finished first.")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set(cx, |board| {
                        if at < board.settings.seats.len() {
                            board.settings.seats.remove(at);
                        }
                    })
                }))
        });
        self.render_agent(Slot::Seat(at), Some(&seat.pick()), remove, cx)
    }
}
