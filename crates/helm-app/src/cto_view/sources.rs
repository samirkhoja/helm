//! What the CTO learns from, and what learns it: the page before Start, and
//! the same choices afterwards.

use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use helm_core::ConfigOption;

use super::*;
use crate::cto::Source;

impl CtoView {
    /// Before anything was sent anywhere: what was found, and what Start does.
    pub(super) fn render_start(&self, cx: &mut Context<Self>) -> AnyElement {
        let cto = self.cto.read(cx);
        let intro = v_flex()
            .gap_1p5()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text())
                    .child("Teach Helm how you decide"),
            )
            .child(div().text_sm().text_color(palette::muted()).child(
                "Helm learns from choices you've already made: questions you answered, plans \
                     you approved or sent back, and what you told your agents.",
            ));
        if !cto.has_looked() || cto.is_reading() {
            return page(
                "cto-start",
                v_flex().gap_5().child(intro).child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(palette::subtle())
                        .child(Spinner::new().with_size(px(14.)).color(palette::running()))
                        .child("Looking through your sessions, on this Mac"),
                ),
            );
        }
        let sources = cto.sources();
        if sources.is_empty() {
            return page(
                "cto-start",
                v_flex().gap_5().child(intro).child(small(
                    "Helm found no Claude Code, Codex or Helm sessions with choices of yours yet.",
                )),
            );
        }
        let tokens: usize = included(&sources).map(|source| source.tokens).sum();
        let (batches, held) = cto.plan();
        let agent = self.agent_name(cx);
        let mut steps = vec![format!(
            "{} read about {} tokens of moments, plus what {agent} adds itself.",
            count(batches, "short run"),
            items::compact_tokens(tokens as u64)
        )];
        steps.push(match held {
            0 => "There are too few answered questions, so there won't be a check."
                .into(),
            held => format!(
                "Your {held} latest answers are kept back. Then those questions are asked again, so you can see how often the picks match yours."
            ),
        });
        steps.push(format!(
            "What's ticked goes to {agent}, on your own plan. Keys, passwords and addresses \
             Helm recognizes are taken out first."
        ));
        let body = v_flex()
            .gap_6()
            .child(intro)
            .child(self.render_projects(&sources, cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Learned by"))
                    .child(self.render_agent(cx)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("When you press Start"))
                    .children(steps.into_iter().map(|step| {
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .text_color(palette::muted())
                            .child(div().text_color(palette::subtle()).child("•"))
                            .child(div().flex_1().min_w_0().child(step))
                    })),
            )
            .child(
                h_flex().child(
                    Button::new("cto-start")
                        .label("Start")
                        .icon(Icon::new(IconName::Play))
                        .primary()
                        .disabled(batches == 0)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.cto.update(cx, |cto, cx| cto.start(cx))
                        })),
                ),
            );
        page("cto-start", body)
    }

    /// The same choices, once it's under way.
    pub(super) fn render_sources(&self, cx: &mut Context<Self>) -> AnyElement {
        let cto = self.cto.read(cx);
        let sources = cto.sources();
        let daily = cto.settings.daily;
        let read_at = cto.settings.read_at;
        let reading = cto.is_reading();
        let failed = cto.unread_files;
        let logged = cto.logged();
        let body = v_flex()
            .gap_6()
            .child(self.render_projects(&sources, cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Learned by"))
                    .child(self.render_agent(cx)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("New sessions"))
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                Switch::new("cto-daily")
                                    .checked(daily)
                                    .label("Learn from them once a day")
                                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.cto.update(cx, |cto, cx| cto.set_daily(on, cx));
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("cto-look")
                                    .label("Look now")
                                    .outline()
                                    .small()
                                    .disabled(reading)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cto.update(cx, |cto, cx| cto.look(cx))
                                    })),
                            ),
                    )
                    .child(small(match failed {
                        0 => format!("Last looked {}.", ago(read_at)),
                        failed => format!(
                            "Last looked {}. {} couldn't be read.",
                            ago(read_at),
                            count(failed, "session")
                        ),
                    })),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Log of decisions"))
                    .child(small(match logged {
                        0 => "Every decision made for you is written down here, on this computer, \
                              with what it rested on, the model and the commit."
                            .to_string(),
                        logged => format!(
                            "{} so far, on this computer: each decision made for you, with what \
                             it rested on, the model and the commit. None is ever changed.",
                            match logged {
                                1 => "1 entry".to_string(),
                                logged => format!("{logged} entries"),
                            }
                        ),
                    }))
                    .when(logged > 0, |log| {
                        log.child(self.render_delete(Delete::Log, cx))
                    }),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Start over"))
                    .child(small(
                        "Deletes the records and the moments they came from. Your sessions stay \
                         where they are. The log stays too, without what you said in them.",
                    ))
                    .child(self.render_delete(Delete::Knowledge, cx)),
            );
        page("cto-sources", body)
    }

    /// A button that deletes something, once it's confirmed.
    fn render_delete(&self, what: Delete, cx: &mut Context<Self>) -> Div {
        let (id, label, ask) = match what {
            Delete::Knowledge => ("cto-forget", "Forget everything", "Forget everything…"),
            Delete::Log => ("cto-clear-log", "Clear log", "Clear log…"),
        };
        if self.confirms != Some(what) {
            return h_flex().child(
                Button::new(id)
                    .label(ask)
                    .icon(Icon::new(IconName::Trash))
                    .outline()
                    .small()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.confirms = Some(what);
                        cx.notify();
                    })),
            );
        }
        h_flex()
            .gap_2()
            .child(
                Button::new(SharedString::from(format!("{id}-yes")))
                    .label(label)
                    .danger()
                    .small()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.confirms = None;
                        match what {
                            Delete::Knowledge => {
                                this.tab = Tab::Records;
                                this.cto.update(cx, |cto, cx| {
                                    cto.forget(cx);
                                    cto.look(cx);
                                });
                            }
                            Delete::Log => this.cto.update(cx, |cto, cx| cto.clear_log(cx)),
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("{id}-no")))
                    .label("Keep it")
                    .ghost()
                    .small()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirms = None;
                        cx.notify();
                    })),
            )
    }

    fn render_projects(&self, sources: &[Source], cx: &mut Context<Self>) -> Div {
        v_flex().gap_2().child(heading("Projects")).child(
            v_flex()
                .rounded_lg()
                .border_1()
                .border_color(palette::hairline())
                .children(sources.iter().enumerate().map(|(at, source)| {
                    let folder = source.folder.clone();
                    let mut found = Vec::new();
                    if source.answers > 0 {
                        found.push(count(source.answers, "answer"));
                    }
                    if source.messages > 0 {
                        found.push(count(source.messages, "message"));
                    }
                    if source.tokens > 0 {
                        found.push(format!(
                            "~{} tokens",
                            items::compact_tokens(source.tokens as u64)
                        ));
                    } else {
                        found.push("Left out".into());
                    }
                    h_flex()
                        .gap_3()
                        .px_3()
                        .py_1p5()
                        .when(at > 0, |row| {
                            row.border_t_1().border_color(palette::hairline())
                        })
                        .child(
                            div().flex_1().min_w_0().child(
                                Checkbox::new(SharedString::from(format!("cto-{folder}")))
                                    .text_sm()
                                    .label(source.name.clone())
                                    .checked(source.included)
                                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.cto.update(cx, |cto, cx| {
                                            cto.include(&folder, on, cx);
                                        });
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child(found.join(" · ")),
                        )
                })),
        )
    }

    fn agent_name(&self, cx: &App) -> SharedString {
        let state = AppState::global(cx);
        match &self.cto.read(cx).settings.harness {
            Some(id) => state.harness_name(id).into(),
            None => state.default_harness().name.into(),
        }
    }

    /// The agent that learns, with its model and how hard it thinks.
    fn render_agent(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx);
        let settings = &self.cto.read(cx).settings;
        let harness = settings
            .harness
            .clone()
            .unwrap_or_else(|| state.default_harness().id);
        let (chosen_model, chosen_reasoning) = (settings.model.clone(), settings.reasoning.clone());
        let name = state.harness_name(&harness);
        let model = state.model_setting(&harness).cloned();
        let reasoning = state.reasoning_for_model(&harness, chosen_model.as_deref());
        let this = cx.entity().downgrade();
        let current = harness.clone();
        let agent = Button::new("cto-harness")
            .label(name.clone())
            .ghost()
            .small()
            .dropdown_caret(true)
            .tooltip("Choose the agent")
            .dropdown_menu(move |mut menu, _, cx| {
                for choice in AppState::global(cx).harnesses() {
                    let (this, chosen) = (this.clone(), choice.clone());
                    menu = menu.item(
                        PopupMenuItem::new(items::harness_label(choice, cx))
                            .checked(choice.id == current)
                            .on_click(move |_, _, cx| {
                                // So its models can be chosen here.
                                let home = dirs::home_dir().unwrap_or_default();
                                app_state::learn_settings(&chosen, &home, cx);
                                let id = chosen.id.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.cto
                                        .update(cx, |cto, cx| cto.choose_agent(&id, None, None, cx))
                                });
                            }),
                    );
                }
                menu
            });
        let by_model = harness.clone();
        let (by_reasoning, kept_model) = (harness.clone(), chosen_model.clone());
        h_flex()
            .w_full()
            .min_h(px(40.))
            .pl_2p5()
            .pr_1()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .child(items::agent_tile(
                &harness,
                &name,
                20.,
                None,
                palette::panel(),
            ))
            .child(agent)
            .children(model.map(|setting| {
                self.render_pick(
                    "cto-model",
                    setting,
                    chosen_model,
                    cx,
                    move |cto, value, cx| cto.choose_agent(&by_model, Some(value), None, cx),
                )
            }))
            .children(reasoning.map(|setting| {
                self.render_pick(
                    "cto-reasoning",
                    setting,
                    chosen_reasoning,
                    cx,
                    move |cto, value, cx| {
                        cto.choose_agent(&by_reasoning, kept_model.clone(), Some(value), cx)
                    },
                )
            }))
            .into_any_element()
    }

    /// A menu of what a setting of the agent can be.
    fn render_pick(
        &self,
        id: &'static str,
        setting: ConfigOption,
        picked: Option<String>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Cto, String, &mut Context<Cto>) + Clone + 'static,
    ) -> AnyElement {
        let chosen = picked
            .or_else(|| setting.current_value().map(str::to_string))
            .unwrap_or_default();
        let choices = setting.choices().to_vec();
        let cto = self.cto.downgrade();
        let _ = cx;
        Button::new(id)
            .label(setting.choice_label(&chosen))
            .ghost()
            .small()
            .dropdown_caret(true)
            .tooltip(format!("Choose the {}", setting.name.to_lowercase()))
            .dropdown_menu(move |mut menu, _, _| {
                for option in &choices {
                    let (cto, value, set) = (cto.clone(), option.value.clone(), set.clone());
                    menu = menu.item(
                        PopupMenuItem::new(option.name.clone())
                            .checked(option.value == chosen)
                            .on_click(move |_, _, cx| {
                                let _ = cto.update(cx, |cto, cx| set(cto, value.clone(), cx));
                            }),
                    );
                }
                menu.max_h(px(420.)).scrollable(true)
            })
            .into_any_element()
    }
}

fn included(sources: &[Source]) -> impl Iterator<Item = &Source> {
    sources.iter().filter(|source| source.included)
}
