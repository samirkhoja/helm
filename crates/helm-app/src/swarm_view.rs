//! Swarm views: the New swarm sheet, and the rail's Agents and Tasks tabs.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::swarm::{
    AgentPhase, DEFAULT_HANDLES, HELM, HUMAN, MergePolicy, MessageKind, Recipient, Swarm,
    SwarmKind, SwarmRole, SwarmState, TaskStatus,
};
use helm_core::{ConfigCategory, ProjectId, SwarmId, ThreadId};
use helm_harness::Harness;
use helm_store::now_ms;

use crate::app_state::{self, AppState};
use crate::items::{self, StatusLook, icon};
use crate::swarms::Swarms;
use crate::theme::palette;
use crate::thread::{ThreadModel, ThreadStatus};

/// The most agents a swarm can start with.
pub const MAX_AGENTS: usize = 8;

/// An agent the sheet starts, or what workers run on: its harness, and the
/// model and reasoning level it starts on (values of the harness's model and
/// thought-level settings; `None` keeps the agent's own default).
#[derive(Clone, Debug)]
pub struct AgentPick {
    pub harness: Harness,
    pub model: Option<String>,
    pub reasoning: Option<String>,
}

impl AgentPick {
    pub fn new(harness: Harness) -> Self {
        Self {
            harness,
            model: None,
            reasoning: None,
        }
    }
}

/// A setting the sheet chooses for an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Model,
    Reasoning,
}

/// What the New swarm sheet asks Helm to start.
#[derive(Clone)]
pub struct SwarmPlan {
    pub project: ProjectId,
    pub kind: SwarmKind,
    pub goal: String,
    /// The lead (orchestrated), or each peer (mesh).
    pub agents: Vec<AgentPick>,
    /// What every worker runs on, when the human chose (orchestrated). `None`:
    /// the lead picks for each worker.
    pub workers: Option<AgentPick>,
    pub worktrees: bool,
    pub max_workers: u32,
    pub merge_policy: MergePolicy,
}

/// A row of the sheet that picks an agent and its model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// The lead, or a peer.
    Agent(usize),
    /// What workers run on.
    Workers,
}

pub enum SwarmSheetEvent {
    Start(Box<SwarmPlan>),
    Cancel,
}

pub struct SwarmSheet {
    project: ProjectId,
    project_name: SharedString,
    /// Where agents are started to learn their models.
    root: PathBuf,
    goal: Entity<TextareaState>,
    kind: SwarmKind,
    agents: Vec<AgentPick>,
    /// What workers run on, once the human chooses to say.
    workers: Option<AgentPick>,
    worktrees: bool,
    max_workers: u32,
    ask_before_merge: bool,
    /// The project is a git repository with a commit to branch from.
    can_branch: bool,
}

impl EventEmitter<SwarmSheetEvent> for SwarmSheet {}

impl SwarmSheet {
    pub fn new(
        project: ProjectId,
        project_name: SharedString,
        root: PathBuf,
        can_branch: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let goal = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 10).placeholder(
                "What should the swarm get done? The agents split it into tasks on a shared \
                     board and work through them.",
            )
        });
        goal.update(cx, |goal, cx| goal.focus(window, cx));
        let harness = AppState::global(cx).default_harness();
        // So its models can be chosen here.
        app_state::learn_settings(&harness, &root, cx);
        let pick = AgentPick::new(harness);
        Self {
            project,
            project_name,
            root,
            goal,
            kind: SwarmKind::Orchestrated,
            agents: vec![pick.clone(), pick],
            workers: None,
            worktrees: can_branch,
            max_workers: 3,
            ask_before_merge: true,
            can_branch,
        }
    }

    /// Fills in the goal (development builds only).
    #[cfg(feature = "dev-tools")]
    pub fn set_goal(
        &mut self,
        goal: &str,
        kind: SwarmKind,
        agents: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.kind = kind;
        self.goal.update(cx, |state, cx| {
            state.set_value(goal.to_string(), window, cx)
        });
        let pick = self.agents[0].clone();
        self.agents = vec![pick; agents.clamp(1, MAX_AGENTS)];
        cx.notify();
    }

    fn pick_mut(&mut self, slot: Slot) -> Option<&mut AgentPick> {
        match slot {
            Slot::Agent(index) => self.agents.get_mut(index),
            Slot::Workers => self.workers.as_mut(),
        }
    }

    /// A new agent starts on its own defaults, once Helm knows its settings.
    fn set_harness(&mut self, slot: Slot, harness: Harness, cx: &mut Context<Self>) {
        app_state::learn_settings(&harness, &self.root, cx);
        if let Some(pick) = self.pick_mut(slot) {
            *pick = AgentPick::new(harness);
        }
        cx.notify();
    }

    fn set_choice(&mut self, slot: Slot, choice: Choice, value: String, cx: &mut Context<Self>) {
        let state = AppState::global(cx);
        if let Some(pick) = self.pick_mut(slot) {
            match choice {
                Choice::Model => {
                    // A reasoning level the new model doesn't offer goes back
                    // to that model's default.
                    let levels = state.reasoning_for_model(&pick.harness.id, Some(&value));
                    if let Some(reasoning) = &pick.reasoning
                        && !levels.is_some_and(|levels| levels.offers(reasoning))
                    {
                        pick.reasoning = None;
                    }
                    pick.model = Some(value);
                }
                Choice::Reasoning => pick.reasoning = Some(value),
            }
        }
        cx.notify();
    }

    /// Shows or hides the Workers row. It starts from the lead's agent on
    /// its defaults.
    fn choose_workers(&mut self, on: bool, cx: &mut Context<Self>) {
        self.workers = on.then(|| AgentPick::new(self.agents[0].harness.clone()));
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let goal = self.goal.read(cx).value().trim().to_string();
        if goal.is_empty() || self.agents.is_empty() {
            return;
        }
        let led = self.kind == SwarmKind::Orchestrated;
        let agents = if led {
            self.agents[..1].to_vec()
        } else {
            self.agents.clone()
        };
        cx.emit(SwarmSheetEvent::Start(Box::new(SwarmPlan {
            project: self.project,
            kind: self.kind,
            goal,
            agents,
            workers: self.workers.clone().filter(|_| led),
            worktrees: self.worktrees,
            max_workers: self.max_workers,
            merge_policy: if self.ask_before_merge {
                MergePolicy::AskHuman
            } else {
                MergePolicy::LeadMerges
            },
        })));
    }

    /// The two ways a swarm can work, as two equal cards.
    fn render_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let option =
            |label: &'static str, detail: &'static str, kind: SwarmKind, cx: &mut Context<Self>| {
                let selected = self.kind == kind;
                h_flex()
                    .id(label)
                    .flex_1()
                    .flex_basis(px(0.))
                    .min_w_0()
                    .items_start()
                    .gap_2p5()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(if selected {
                        palette::accent().opacity(0.6)
                    } else {
                        palette::hairline()
                    })
                    .bg(if selected {
                        palette::accent().opacity(0.06)
                    } else {
                        palette::base()
                    })
                    .cursor_pointer()
                    .hover(|card| card.border_color(palette::accent().opacity(0.4)))
                    .on_click(cx.listener(move |sheet, _: &ClickEvent, _, cx| {
                        sheet.kind = kind;
                        cx.notify();
                    }))
                    .child(radio(selected))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_xs()
                                    .text_color(palette::subtle())
                                    .child(detail),
                            ),
                    )
            };
        h_flex()
            .w_full()
            .items_stretch()
            .gap_2()
            .child(option(
                "Lead + workers",
                "A lead plans the work, starts a worker per task, then reviews and merges each branch.",
                SwarmKind::Orchestrated,
                cx,
            ))
            .child(option(
                "Peers",
                "Equal agents share one task board and claim tasks as they become ready.",
                SwarmKind::Mesh,
                cx,
            ))
            .into_any_element()
    }

    /// The settings below the agents, as one list of rows.
    fn render_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let led = self.kind == SwarmKind::Orchestrated;
        let max = self.max_workers;
        let row = || h_flex().w_full().min_h(px(44.)).px_3().py_2().gap_3();
        let mut rows: Vec<AnyElement> = Vec::new();
        if led {
            rows.push(
                row()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette::text())
                                    .child("Workers at once"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette::subtle())
                                    .child("More start as others finish."),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .p(px(2.))
                            .rounded_md()
                            .border_1()
                            .border_color(palette::hairline())
                            .child(
                                Button::new("workers-fewer")
                                    .icon(Icon::new(IconName::Minus))
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Fewer")
                                    .disabled(max <= 1)
                                    .on_click(cx.listener(|sheet, _: &ClickEvent, _, cx| {
                                        sheet.max_workers =
                                            sheet.max_workers.saturating_sub(1).max(1);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .w(px(22.))
                                    .text_center()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text())
                                    .child(max.to_string()),
                            )
                            .child(
                                Button::new("workers-more")
                                    .icon(Icon::new(IconName::Plus))
                                    .ghost()
                                    .xsmall()
                                    .tooltip("More")
                                    .disabled(max as usize >= MAX_AGENTS)
                                    .on_click(cx.listener(|sheet, _: &ClickEvent, _, cx| {
                                        sheet.max_workers =
                                            (sheet.max_workers + 1).min(MAX_AGENTS as u32);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
            rows.push(
                row()
                    .child(
                        Checkbox::new("ask-before-merge")
                            .text_sm()
                            .label("Ask me before merging each worker's branch")
                            .checked(self.ask_before_merge)
                            .on_click(cx.listener(|sheet, checked: &bool, _, cx| {
                                sheet.ask_before_merge = *checked;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows.push(
            row()
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            Checkbox::new("swarm-worktrees")
                                .text_sm()
                                .label("Give each agent its own worktree and branch")
                                .checked(self.worktrees)
                                .disabled(!self.can_branch)
                                .on_click(cx.listener(|sheet, checked: &bool, _, cx| {
                                    sheet.worktrees = *checked;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .w_full()
                                .pl_6()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child(if self.can_branch {
                                    "Agents can't overwrite each other's work; you merge their \
                                     branches when you're happy."
                                } else {
                                    "Needs a git repository with at least one commit. Agents \
                                     will share the folder."
                                }),
                        ),
                )
                .into_any_element(),
        );
        let count = rows.len();
        v_flex()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::base())
            .children(rows.into_iter().enumerate().map(move |(index, row)| {
                div()
                    .when(index + 1 < count, |row| {
                        row.border_b_1().border_color(palette::hairline())
                    })
                    .child(row)
            }))
            .into_any_element()
    }

    /// The opt-in for choosing what workers run on.
    fn render_workers_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.workers.is_some();
        v_flex()
            .w_full()
            .px_3()
            .pt_1()
            .gap_0p5()
            .child(
                Checkbox::new("choose-workers")
                    .text_sm()
                    .label("Choose what workers run on")
                    .checked(on)
                    .on_click(cx.listener(|sheet, checked: &bool, _, cx| {
                        sheet.choose_workers(*checked, cx)
                    })),
            )
            .child(
                div()
                    .w_full()
                    .pl_6()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(if on {
                        "Every worker uses these; the lead can't pick others."
                    } else {
                        "Otherwise the lead picks an agent, model and reasoning level for each \
                         task, or uses its own agent's defaults."
                    }),
            )
            .into_any_element()
    }

    /// One agent: who it is, its harness, its model and its reasoning level.
    fn render_row(
        &self,
        slot: Slot,
        name: String,
        pick: &AgentPick,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let harness = &pick.harness;
        let current = harness.id.clone();
        let this = cx.entity().downgrade();
        let key = match slot {
            Slot::Agent(index) => index.to_string(),
            Slot::Workers => "workers".into(),
        };
        let removable =
            matches!(slot, Slot::Agent(_)) && self.agents.len() > 1 && self.kind == SwarmKind::Mesh;
        h_flex()
            .w_full()
            .h(px(44.))
            .pl_3()
            .pr_1p5()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::base())
            .child(items::agent_tile(
                &harness.id,
                &harness.name,
                22.,
                None,
                palette::base(),
            ))
            .child(
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text())
                    .child(name),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("agent-harness-{key}")))
                            .label(harness.name.clone())
                            .ghost()
                            .small()
                            .dropdown_caret(true)
                            .tooltip("Choose the agent")
                            // Built when it opens, not on every draw.
                            .dropdown_menu(move |mut menu, _, cx| {
                                for choice in AppState::global(cx).harnesses() {
                                    let (this, chosen) = (this.clone(), choice.clone());
                                    menu = menu.item(
                                        PopupMenuItem::new(items::harness_label(choice, cx))
                                            .checked(choice.id == current)
                                            .on_click(move |_, _, cx| {
                                                let chosen = chosen.clone();
                                                let _ = this.update(cx, |sheet, cx| {
                                                    sheet.set_harness(slot, chosen, cx)
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .children(self.render_choice(slot, &key, pick, Choice::Model, cx))
                    .children(self.render_choice(slot, &key, pick, Choice::Reasoning, cx)),
            )
            .when(removable, |row| {
                let Slot::Agent(index) = slot else {
                    return row;
                };
                row.child(
                    Button::new(SharedString::from(format!("agent-remove-{key}")))
                        .icon(Icon::new(IconName::Close))
                        .ghost()
                        .small()
                        .tooltip("Remove this agent")
                        .on_click(cx.listener(move |sheet, _: &ClickEvent, _, cx| {
                            sheet.agents.remove(index);
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    /// The model or reasoning-level picker for one agent: the choices its
    /// harness offers, like the new-thread composer's. Reasoning levels are
    /// the chosen model's. There's no reasoning picker for a harness without
    /// that setting.
    fn render_choice(
        &self,
        slot: Slot,
        key: &str,
        pick: &AgentPick,
        choice: Choice,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let harness = &pick.harness;
        let state = AppState::global(cx);
        let (id, setting, picked) = match choice {
            Choice::Model => (
                SharedString::from(format!("agent-model-{key}")),
                state.model_setting(&harness.id).cloned(),
                &pick.model,
            ),
            Choice::Reasoning => (
                SharedString::from(format!("agent-reasoning-{key}")),
                state.reasoning_for_model(&harness.id, pick.model.as_deref()),
                &pick.reasoning,
            ),
        };
        let Some(setting) = setting else {
            if choice == Choice::Reasoning {
                return None;
            }
            if state.is_learning(&harness.id) {
                let label = format!("Loading {}'s settings…", harness.name);
                return Some(
                    div()
                        .id(id)
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                        .child(Spinner::new().with_size(px(14.)).color(palette::subtle()))
                        .into_any_element(),
                );
            }
            // Not seen yet (not installed, or it didn't start): it runs on
            // its own default.
            return Some(
                Button::new(id)
                    .label("Default model")
                    .ghost()
                    .small()
                    .disabled(true)
                    .into_any_element(),
            );
        };
        let chosen = picked
            .clone()
            .or_else(|| setting.current_value().map(str::to_string))
            .unwrap_or_default();
        let choices = setting.choices().to_vec();
        let this = cx.entity().downgrade();
        let button = Button::new(id)
            .label(setting.choice_label(&chosen))
            .ghost()
            .small()
            .dropdown_caret(true);
        let button = match choice {
            Choice::Model => button.tooltip("Choose the model"),
            Choice::Reasoning => button
                .icon(Icon::new(IconName::Brain))
                .tooltip(format!("Choose the {}", setting.name.to_lowercase())),
        };
        Some(
            button
                .dropdown_menu(move |mut menu, _, _| {
                    let mut group: Option<String> = None;
                    for option in &choices {
                        if option.group != group {
                            if let Some(name) = &option.group {
                                menu = menu.label(name.clone());
                            }
                            group = option.group.clone();
                        }
                        let (this, value) = (this.clone(), option.value.clone());
                        menu = menu.item(
                            PopupMenuItem::new(option.name.clone())
                                .checked(option.value == chosen)
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    let _ = this.update(cx, |sheet, cx| {
                                        sheet.set_choice(slot, choice, value, cx)
                                    });
                                }),
                        );
                    }
                    menu.max_h(px(420.)).scrollable(true)
                })
                .into_any_element(),
        )
    }
}

/// A radio button's dot, filled when chosen.
fn radio(selected: bool) -> AnyElement {
    div()
        .mt(px(2.))
        .size(px(16.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(if selected {
            palette::accent()
        } else {
            palette::subtle()
        })
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |dot| {
            dot.child(div().size(px(8.)).rounded_full().bg(palette::accent()))
        })
        .into_any_element()
}

/// A small heading over a part of the sheet.
fn section(label: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::subtle())
        .child(label)
}

impl Render for SwarmSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.goal.read(cx).value().trim().is_empty();
        let led = self.kind == SwarmKind::Orchestrated;
        let mode = self.render_mode(cx);
        let options = self.render_options(cx);
        let agents: Vec<AnyElement> = if led {
            let mut rows = vec![
                self.render_row(Slot::Agent(0), "Lead".into(), &self.agents[0], cx),
                self.render_workers_toggle(cx),
            ];
            if let Some(workers) = &self.workers {
                rows.push(self.render_row(Slot::Workers, "Workers".into(), workers, cx));
            }
            rows
        } else {
            self.agents
                .iter()
                .enumerate()
                .map(|(index, pick)| {
                    let name = format!("@{}", DEFAULT_HANDLES[index]);
                    self.render_row(Slot::Agent(index), name, pick, cx)
                })
                .collect()
        };
        // The sheet sits 80px from the window's top; it keeps a margin at the
        // bottom and at the sides, and its middle scrolls when it can't fit.
        let viewport = window.viewport_size();
        let width = px(600.).min(viewport.width - px(48.));
        let max_height = (viewport.height - px(120.)).max(px(320.));

        let header = h_flex()
            .flex_shrink_0()
            .px_5()
            .pt_5()
            .pb_3()
            .gap_2()
            .child(icon(IconName::UsersRound).text_color(palette::accent()))
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text())
                    .child("New swarm"),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(palette::subtle())
                    .child(format!("in {}", self.project_name)),
            );

        let body = v_flex()
            .id("swarm-sheet-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .pb_4()
            .gap_5()
            .child(
                v_flex().gap_1p5().child(section("Goal")).child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(palette::hairline())
                        .bg(palette::base())
                        .child(Textarea::new(&self.goal).appearance(false)),
                ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section("How they work"))
                    .child(mode),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section("Agents"))
                    .child(
                        div()
                            .w_full()
                            .pb_0p5()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(if led {
                                "The lead plans the tasks and reviews the work. It can pick an \
                                 agent, model and reasoning level for each worker."
                            } else {
                                "The first plans the board; the others claim tasks as they \
                                 become ready. Mix agents freely."
                            }),
                    )
                    .children(agents)
                    .when(!led && self.agents.len() < MAX_AGENTS, |list| {
                        list.child(
                            h_flex().child(
                                Button::new("agent-add")
                                    .label("Add agent")
                                    .icon(Icon::new(IconName::Plus))
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|sheet, _: &ClickEvent, _, cx| {
                                        let pick =
                                            sheet.agents.last().cloned().unwrap_or_else(|| {
                                                AgentPick::new(
                                                    AppState::global(cx).default_harness(),
                                                )
                                            });
                                        sheet.agents.push(pick);
                                        cx.notify();
                                    })),
                            ),
                        )
                    }),
            )
            .child(v_flex().gap_1p5().child(section("Options")).child(options));

        let footer = h_flex()
            .flex_shrink_0()
            .px_5()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(palette::hairline())
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child("⌘↩ starts · Esc cancels"),
            )
            .child(
                Button::new("swarm-cancel")
                    .label("Cancel")
                    .ghost()
                    .on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SwarmSheetEvent::Cancel)),
                    ),
            )
            .child(
                Button::new("swarm-start")
                    .label("Start swarm")
                    .icon(Icon::new(IconName::Play))
                    .primary()
                    .disabled(empty)
                    .on_click(cx.listener(|sheet, _: &ClickEvent, _, cx| sheet.start(cx))),
            );

        v_flex()
            .id("swarm-sheet")
            .w(width)
            .max_h(max_height)
            .rounded_xl()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .shadow_lg()
            .overflow_hidden()
            // ⌘↩ starts from anywhere in the sheet, the goal included.
            .capture_key_down(cx.listener(|sheet, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers.platform {
                    sheet.start(cx);
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(body)
            .child(footer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwarmTab {
    Agents,
    Tasks,
}

pub enum SwarmPanelEvent {
    Open(ThreadId),
}

/// The rail's view of one swarm.
pub struct SwarmPanel {
    swarm: SwarmId,
    swarms: Entity<Swarms>,
    pub tab: SwarmTab,
    composer: Entity<TextareaState>,
    /// Who the composer writes to; `None` is everyone.
    recipient: Option<String>,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SwarmPanelEvent> for SwarmPanel {}

impl SwarmPanel {
    pub fn new(
        swarm: SwarmId,
        swarms: Entity<Swarms>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .placeholder("Message the swarm…")
                .submit_on_enter(true)
        });
        let subscriptions = vec![
            cx.observe(&swarms, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &composer,
                window,
                |panel, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { shift: false, .. } = event {
                        panel.send(window, cx);
                    }
                },
            ),
        ];
        Self {
            swarm,
            swarms,
            tab: SwarmTab::Agents,
            composer,
            recipient: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        let to = match &self.recipient {
            Some(handle) => Recipient::Agent(handle.clone()),
            None => Recipient::All,
        };
        let swarm = self.swarm;
        let result = self.swarms.update(cx, |swarms, cx| {
            swarms.send_from_human(swarm, to, &body, cx)
        });
        match result {
            Ok(()) => {
                self.error = None;
                self.composer
                    .update(cx, |composer, cx| composer.set_value("", window, cx));
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn render_header(&self, swarm: &Swarm, cx: &mut Context<Self>) -> AnyElement {
        let counts = swarm.board.counts();
        let id = self.swarm;
        let state = swarm.state;
        let toggle = match state {
            SwarmState::Running => Some(
                Button::new("swarm-pause")
                    .icon(Icon::new(IconName::Pause))
                    .ghost()
                    .small()
                    .tooltip("Pause: Helm starts no more turns on its own")
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.swarms.update(cx, |swarms, cx| swarms.pause(id, cx))
                    })),
            ),
            SwarmState::Paused => Some(
                Button::new("swarm-resume")
                    .label("Resume")
                    .icon(Icon::new(IconName::Play))
                    .primary()
                    .small()
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.swarms.update(cx, |swarms, cx| swarms.resume(id, cx))
                    })),
            ),
            SwarmState::Finished => None,
        };
        let actions = self.wrap_up_actions(swarm, cx);
        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .bg(palette::panel_raised())
            .child(
                h_flex()
                    .gap_2()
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
                    )
                    .children(toggle),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette::muted())
                    .line_clamp(3)
                    .child(swarm.goal.clone()),
            )
            .child(progress_bar(&counts))
            .child(div().text_xs().text_color(palette::subtle()).child(
                if swarm.kind == SwarmKind::Orchestrated {
                    format!(
                        "Lead + workers · {} of {} running · {} of {} tasks done · {}",
                        swarm.active_workers(),
                        swarm.settings.max_workers,
                        counts.done,
                        counts.total(),
                        state.label()
                    )
                } else {
                    format!(
                        "Peers · {} agents · {} of {} tasks done · {}",
                        swarm.agents.len(),
                        counts.done,
                        counts.total(),
                        state.label()
                    )
                },
            ))
            .when_some(
                swarm
                    .paused_reason
                    .clone()
                    .filter(|_| state == SwarmState::Paused),
                |card, reason| {
                    card.child(
                        div()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .bg(palette::attention().opacity(0.08))
                            .text_xs()
                            .text_color(palette::attention())
                            .child(reason),
                    )
                },
            )
            .when_some(swarm.finish_summary.clone(), |card, summary| {
                card.child(
                    div().text_xs().text_color(palette::muted()).child(
                        TextView::markdown(
                            SharedString::from(format!("finish-{}", swarm.id)),
                            summary,
                        )
                        .max_lines(6),
                    ),
                )
            })
            .when(!actions.is_empty(), |card| {
                card.child(h_flex().gap_1p5().flex_wrap().children(actions))
            })
            .when_some(
                self.swarms.read(cx).notices.get(&id).cloned(),
                |card, notice| {
                    card.child(
                        div()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .bg(palette::base())
                            .text_xs()
                            .text_color(palette::muted())
                            .child(notice),
                    )
                },
            )
            .into_any_element()
    }

    /// Finishing a swarm, and what to do with its work once it's finished.
    fn wrap_up_actions(&self, swarm: &Swarm, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let id = self.swarm;
        let action = |label: &str, icon_name: Option<IconName>, primary: bool| {
            let button = Button::new(SharedString::from(format!("wrap-{label}")))
                .label(label.to_string())
                .small();
            let button = match icon_name {
                Some(name) => button.icon(Icon::new(name)),
                None => button,
            };
            if primary {
                button.primary()
            } else {
                button.ghost()
            }
        };
        if swarm.state != SwarmState::Finished {
            return vec![
                action("Finish", Some(IconName::CircleStop), false)
                    .tooltip("Stop the agents and wrap up")
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.swarms.update(cx, |swarms, cx| swarms.finish(id, cx))
                    }))
                    .into_any_element(),
            ];
        }
        let mut actions = Vec::new();
        let combining = self.swarms.read(cx).is_combining(id);
        let needs_combining =
            swarm.kind == SwarmKind::Mesh && swarm.integration.is_some() && !swarm.combined();
        if needs_combining {
            actions.push(
                action(
                    if combining {
                        "Combining…"
                    } else {
                        "Combine branches"
                    },
                    Some(IconName::GitMerge),
                    true,
                )
                .disabled(combining)
                .tooltip("Merge each agent's branch into the swarm's integration branch")
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.swarms.update(cx, |swarms, cx| swarms.combine(id, cx))
                }))
                .into_any_element(),
            );
        } else if let Some(integration) = &swarm.integration {
            let base = integration
                .base
                .clone()
                .unwrap_or_else(|| "your branch".into());
            actions.push(
                action(
                    &format!("Merge into {base}"),
                    Some(IconName::GitMerge),
                    true,
                )
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel
                        .swarms
                        .update(cx, |swarms, cx| swarms.merge_into_base(id, cx))
                }))
                .into_any_element(),
            );
        }
        if swarm.integration.is_some() {
            actions.push(
                action("Remove worktrees", None, false)
                    .tooltip("Removes the agents' worktrees; their branches stay")
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel
                            .swarms
                            .update(cx, |swarms, cx| swarms.remove_worktrees(id, cx))
                    }))
                    .into_any_element(),
            );
        }
        actions.push(
            action("Archive", None, false)
                .tooltip("Hide the swarm and its threads; their history is kept")
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.swarms.update(cx, |swarms, cx| swarms.archive(id, cx))
                }))
                .into_any_element(),
        );
        actions
    }

    fn render_agents(&self, swarm: &Swarm, cx: &mut Context<Self>) -> AnyElement {
        let swarms = self.swarms.read(cx);
        let mut cards = Vec::new();
        for agent in &swarm.agents {
            let thread = swarms.thread(swarm.id, &agent.handle);
            let attached = swarms.is_attached(agent.thread);
            let model = thread.as_ref().map(|thread| thread.read(cx));
            let look = swarm_agent_look(swarm, &agent.handle, model);
            let elapsed = model.and_then(|model| model.turn_elapsed());
            let activity = swarm.agent_activity(&agent.handle);
            let state = AppState::global(cx);
            // The model and reasoning level its session runs on, else the
            // ones it was given.
            let live = model
                .map(|thread| thread.transcript.config.as_slice())
                .unwrap_or_default();
            let label =
                |category: ConfigCategory, chosen: &Option<String>| {
                    helm_core::select_setting(live, &category)
                        .map(|setting| setting.current_label())
                        .or_else(|| {
                            let chosen = chosen.as_ref()?;
                            let settings =
                                state.settings_for_model(&agent.harness, agent.model.as_deref());
                            let known = helm_core::select_setting(&settings, &category);
                            Some(known.map_or_else(
                                || chosen.clone(),
                                |setting| setting.choice_label(chosen),
                            ))
                        })
                };
            let mut parts = vec![state.harness_name(&agent.harness)];
            parts.extend(label(ConfigCategory::Model, &agent.model));
            parts.extend(
                label(ConfigCategory::ThoughtLevel, &agent.reasoning)
                    .map(|level| format!("{level} reasoning")),
            );
            let harness = parts.join(" · ");
            let thread_id = agent.thread;
            let word = match elapsed {
                Some(elapsed) if look.spinner => {
                    format!("{} · {}", look.word, items::duration_label(elapsed))
                }
                _ => look.word.to_string(),
            };
            cards.push(
                v_flex()
                    .id(SharedString::from(format!("agent-card-{}", agent.handle)))
                    .gap_1()
                    .p_2p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(palette::hairline())
                    .hover(|style| style.bg(palette::hover()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SwarmPanelEvent::Open(thread_id))
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(items::status_icon(Some(&look)))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text())
                                    .child(format!("@{}", agent.handle)),
                            )
                            .when(agent.role == SwarmRole::Lead, |row| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .rounded_md()
                                        .bg(palette::accent().opacity(0.12))
                                        .text_xs()
                                        .text_color(palette::accent())
                                        .child("Lead"),
                                )
                            })
                            .child(div().flex_1())
                            .child(mcp_chip(attached)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .child(div().flex_shrink_0().text_color(look.color).child(word))
                            .when_some(activity, |row, activity| {
                                row.child(div().text_color(palette::subtle()).child("·"))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(palette::muted())
                                            .child(activity),
                                    )
                            }),
                    )
                    // Its agent, model and reasoning level, on a line of
                    // their own: the rail is narrow.
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(harness),
                    )
                    .into_any_element(),
            );
        }

        // Helm's own notes show in each agent's transcript; the log is for
        // what agents and you said.
        let log: Vec<AnyElement> = swarm
            .mail
            .messages
            .iter()
            .filter(|message| message.from != HELM)
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|message| {
                let from = match message.from.as_str() {
                    HUMAN => "you".to_string(),
                    HELM => "Helm".to_string(),
                    handle => format!("@{handle}"),
                };
                let to = match &message.to {
                    Recipient::Agent(handle) => format!("@{handle}"),
                    other => other.label(),
                };
                let age = items::relative_time(std::time::Duration::from_millis(
                    (now_ms() - message.at).max(0) as u64,
                ));
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if message.kind == MessageKind::Note {
                                        palette::subtle()
                                    } else {
                                        palette::text()
                                    })
                                    .child(from),
                            )
                            .child(div().text_color(palette::subtle()).child(format!("→ {to}")))
                            .child(div().flex_1())
                            .child(div().text_color(palette::subtle()).child(age)),
                    )
                    .child(
                        div().text_xs().text_color(palette::muted()).child(
                            TextView::markdown(
                                SharedString::from(format!(
                                    "swarm-message-{}-{}",
                                    swarm.id, message.seq
                                )),
                                message.body.clone(),
                            )
                            .max_lines(4),
                        ),
                    )
                    .into_any_element()
            })
            .collect();

        let handles: Vec<String> = swarm
            .agents
            .iter()
            .map(|agent| agent.handle.clone())
            .collect();
        let recipient_label = match &self.recipient {
            Some(handle) => format!("To @{handle}"),
            None => "To everyone".to_string(),
        };
        let this = cx.entity().downgrade();
        let current = self.recipient.clone();

        v_flex()
            .gap_3()
            .child(v_flex().gap_1p5().children(cards))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::subtle())
                            .child(icon(IconName::MessagesSquare))
                            .child("Messages"),
                    )
                    .when(log.is_empty(), |section| {
                        section.child(
                            div()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child("No messages yet."),
                        )
                    })
                    .children(log),
            )
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(palette::hairline())
                    .bg(palette::base())
                    .child(Textarea::new(&self.composer).appearance(false))
                    .child(
                        h_flex()
                            .child(
                                Button::new("swarm-recipient")
                                    .label(recipient_label)
                                    .ghost()
                                    .xsmall()
                                    .dropdown_caret(true)
                                    .dropdown_menu(move |menu, _, _| {
                                        let everyone = this.clone();
                                        let mut menu = menu.item(
                                            PopupMenuItem::new("Everyone")
                                                .checked(current.is_none())
                                                .on_click(move |_, _, cx| {
                                                    let _ = everyone.update(cx, |panel, cx| {
                                                        panel.recipient = None;
                                                        cx.notify();
                                                    });
                                                }),
                                        );
                                        for handle in &handles {
                                            let (this, chosen) = (this.clone(), handle.clone());
                                            menu = menu.item(
                                                PopupMenuItem::new(format!("@{handle}"))
                                                    .checked(current.as_ref() == Some(handle))
                                                    .on_click(move |_, _, cx| {
                                                        let chosen = chosen.clone();
                                                        let _ = this.update(cx, |panel, cx| {
                                                            panel.recipient = Some(chosen);
                                                            cx.notify();
                                                        });
                                                    }),
                                            );
                                        }
                                        menu
                                    }),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("swarm-send")
                                    .icon(Icon::new(IconName::Send))
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Send (Enter). Delivered when they're idle.")
                                    .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                        panel.send(window, cx)
                                    })),
                            ),
                    ),
            )
            .when_some(self.error.clone(), |panel, error| {
                panel.child(div().text_xs().text_color(palette::danger()).child(error))
            })
            .into_any_element()
    }

    fn render_tasks(&self, swarm: &Swarm) -> AnyElement {
        let groups = [
            TaskStatus::InProgress,
            TaskStatus::Review,
            TaskStatus::Todo,
            TaskStatus::Done,
            TaskStatus::Cancelled,
        ];
        let mut sections = Vec::new();
        for status in groups {
            let tasks: Vec<_> = swarm
                .board
                .tasks
                .iter()
                .filter(|task| task.status == status)
                .collect();
            if tasks.is_empty() {
                continue;
            }
            let rows = tasks.into_iter().map(|task| {
                let waiting = swarm.board.waiting_on(task);
                let (state_icon, color) = task_look(task.status, !waiting.is_empty());
                let detail = match (&task.owner, task.status) {
                    (_, TaskStatus::Todo) if !waiting.is_empty() => Some(format!(
                        "waits on {}",
                        waiting
                            .iter()
                            .map(|number| format!("T{number}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                    (Some(owner), _) => Some(format!("@{owner}")),
                    (None, TaskStatus::Todo) => Some("ready".into()),
                    _ => None,
                };
                v_flex()
                    .gap_0p5()
                    .py_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(icon(state_icon).text_color(color))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(palette::subtle())
                                    .child(format!("T{}", task.number)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if status.is_closed() {
                                        palette::muted()
                                    } else {
                                        palette::text()
                                    })
                                    .child(task.title.clone()),
                            )
                            .when_some(detail, |row, detail| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(palette::subtle())
                                        .child(detail),
                                )
                            }),
                    )
                    .when_some(task.summary.clone(), |row, summary| {
                        row.child(
                            div().pl_6().text_xs().text_color(palette::muted()).child(
                                TextView::markdown(
                                    SharedString::from(format!(
                                        "task-summary-{}-{}",
                                        swarm.id, task.number
                                    )),
                                    summary,
                                )
                                .max_lines(2),
                            ),
                        )
                    })
            });
            sections.push(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::subtle())
                            .child(status.label()),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }
        v_flex()
            .gap_3()
            .when(sections.is_empty(), |list| {
                list.child(
                    div()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child("The board is empty. The first agent plans it."),
                )
            })
            .children(sections)
            .into_any_element()
    }
}

impl SwarmPanel {
    fn render_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(swarm) = self.swarms.read(cx).get(self.swarm).cloned() else {
            return div()
                .text_xs()
                .text_color(palette::subtle())
                .child("This swarm is gone.")
                .into_any_element();
        };
        let body = match self.tab {
            SwarmTab::Agents => self.render_agents(&swarm, cx),
            SwarmTab::Tasks => self.render_tasks(&swarm),
        };
        let hub_error = self.swarms.read(cx).hub_error.clone();
        v_flex()
            .w_full()
            .gap_3()
            .when_some(hub_error, |panel, error| {
                panel.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(palette::danger().opacity(0.08))
                        .text_xs()
                        .text_color(palette::danger())
                        .child(format!("{error} Agents can't use the swarm tools.")),
                )
            })
            .child(self.render_header(&swarm, cx))
            .child(body)
            .into_any_element()
    }
}

impl Render for SwarmPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The panel scrolls itself, so the rail can reuse it while the rest of
        // the window redraws.
        items::rail_scroll("swarm-panel-scroll", self.render_panel(window, cx))
    }
}

/// A thin bar split by task state.
pub fn progress_bar(counts: &helm_core::swarm::BoardCounts) -> AnyElement {
    let total = counts.total().max(1) as f32;
    let segment = |count: usize, color: Hsla| {
        div()
            .h_full()
            .flex_basis(relative(count as f32 / total))
            .bg(color)
    };
    h_flex()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .overflow_hidden()
        .bg(palette::hover())
        .when(counts.total() > 0, |bar| {
            bar.child(segment(counts.done, palette::success()))
                .child(segment(counts.review, palette::review()))
                .child(segment(counts.in_progress, palette::running()))
        })
        .into_any_element()
}

fn task_look(status: TaskStatus, blocked: bool) -> (IconName, Hsla) {
    match status {
        TaskStatus::Todo if blocked => (IconName::Clock, palette::subtle()),
        TaskStatus::Todo => (IconName::CircleDashed, palette::muted()),
        TaskStatus::InProgress => (IconName::LoaderCircle, palette::running()),
        TaskStatus::Review => (IconName::Eye, palette::review()),
        TaskStatus::Done => (IconName::CircleCheck, palette::success()),
        TaskStatus::Cancelled => (IconName::CircleX, palette::subtle()),
    }
}

fn quiet(word: &'static str, icon: IconName) -> StatusLook {
    StatusLook {
        word,
        color: palette::subtle(),
        spinner: false,
        icon,
    }
}

/// A swarm agent's state, from its phase, its task and its thread.
pub fn swarm_agent_look(swarm: &Swarm, handle: &str, thread: Option<&ThreadModel>) -> StatusLook {
    let Some(agent) = swarm.agent(handle) else {
        return quiet("Missing", IconName::CircleX);
    };
    let look = match (agent.phase, thread) {
        (AgentPhase::Queued, _) => return quiet("Queued", IconName::Clock),
        (AgentPhase::Merged, _) => {
            return StatusLook {
                word: "Merged",
                color: palette::success(),
                spinner: false,
                icon: IconName::GitMerge,
            };
        }
        (AgentPhase::Stopped, _) => return quiet("Stopped", IconName::Circle),
        (AgentPhase::Active, Some(thread)) => agent_look(thread),
        (AgentPhase::Active, None) => return quiet("Starting", IconName::LoaderCircle),
    };
    let in_review = swarm
        .board
        .tasks
        .iter()
        .any(|task| task.owner.as_deref() == Some(handle) && task.status == TaskStatus::Review);
    let waiting = swarm.merges.iter().any(|merge| merge.handle == handle);
    if in_review && !look.spinner && look.color != palette::attention() {
        return StatusLook {
            word: if waiting {
                "Merge waits on you"
            } else {
                "In review"
            },
            color: if waiting {
                palette::attention()
            } else {
                palette::review()
            },
            spinner: false,
            icon: IconName::Eye,
        };
    }
    look
}

/// An agent's state as the swarm views show it: never blank.
pub fn agent_look(thread: &ThreadModel) -> StatusLook {
    if let Some(look) = items::thread_status_look(&thread.status, false) {
        return look;
    }
    match thread.status {
        ThreadStatus::Draft => quiet("Waiting", IconName::Clock),
        ThreadStatus::Dormant | ThreadStatus::Exited => quiet("Stopped", IconName::Circle),
        _ => quiet("Idle", IconName::Circle),
    }
}

/// Whether the agent's MCP connection to Helm is open.
pub fn mcp_chip(attached: bool) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .gap_1()
        .px_1p5()
        .rounded_md()
        .bg(palette::base())
        .text_xs()
        .text_color(if attached {
            palette::success()
        } else {
            palette::subtle()
        })
        .child(div().size(px(6.)).rounded_full().bg(if attached {
            palette::success()
        } else {
            palette::subtle().opacity(0.5)
        }))
        .child("MCP")
        .into_any_element()
}
