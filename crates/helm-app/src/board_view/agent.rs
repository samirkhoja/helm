//! Choosing what an agent runs on: for a place on the board, or for one issue.

use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use helm_core::ConfigOption;
use helm_core::board::AgentPick;

use super::*;

/// What an issue runs on when nothing is chosen for it.
const ANY_AGENT: &str = "Any free agent";

/// What an agent is being chosen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    /// One of the board's places.
    Seat(usize),
    /// The issue that's being written, which can do without.
    Issue,
}

impl Slot {
    fn id(self, what: &str) -> SharedString {
        match self {
            Slot::Seat(at) => format!("seat-{what}-{at}").into(),
            Slot::Issue => format!("issue-{what}").into(),
        }
    }
}

impl BoardView {
    pub(super) fn choose_agent(
        &mut self,
        slot: Slot,
        pick: Option<AgentPick>,
        cx: &mut Context<Self>,
    ) {
        match (slot, pick) {
            (Slot::Seat(at), Some(pick)) => self.set(cx, |board| {
                if let Some(seat) = board.settings.seats.get_mut(at) {
                    seat.run_on(pick);
                }
            }),
            // A place always has an agent.
            (Slot::Seat(_), None) => {}
            (Slot::Issue, pick) => {
                self.agent = pick;
                cx.notify();
            }
        }
    }

    /// The agent chosen for `slot`, with menus for it, its model and its
    /// reasoning level; at the end of the row `last`, and under it what to
    /// know about that agent.
    pub(super) fn render_agent(
        &self,
        slot: Slot,
        pick: Option<&AgentPick>,
        last: Option<Button>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let harness = self.render_harness_menu(slot, pick, cx);
        let row = h_flex()
            .w_full()
            .min_h(px(40.))
            .pl_2p5()
            .pr_1()
            // For when what's chosen takes two lines.
            .py_1p5()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline());
        let Some(pick) = pick else {
            return row.child(harness).children(last).into_any_element();
        };
        let state = AppState::global(cx);
        let name = state.harness_name(&pick.harness);
        let model = state.model_setting(&pick.harness).cloned();
        let reasoning = state.reasoning_for_model(&pick.harness, pick.model.as_deref());
        // Known once Helm has seen what the agent offers.
        let offered = state.agent_settings(&pick.harness);
        let decides = !offered.is_empty() && helm_core::board::asking_mode(offered).is_none();
        // With Auto on for the board.
        let cant = !offered.is_empty()
            && !decides
            && helm_core::board::auto_mode(offered).is_none()
            && self.board(cx).is_some_and(|board| board.settings.auto);
        let model = model.map(|setting| {
            let of = pick.clone();
            let chosen = pick.model.clone();
            self.render_pick(slot, "model", setting, chosen, cx, move |value| AgentPick {
                model: Some(value),
                reasoning: None,
                ..of.clone()
            })
        });
        let reasoning = reasoning.map(|setting| {
            let of = pick.clone();
            let chosen = pick.reasoning.clone();
            self.render_pick(slot, "reasoning", setting, chosen, cx, move |value| {
                AgentPick {
                    reasoning: Some(value),
                    ..of.clone()
                }
            })
        });
        let row = row
            .child(items::agent_tile(
                &pick.harness,
                &name,
                20.,
                None,
                palette::panel(),
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .child(harness)
                    .children(model)
                    .children(reasoning),
            )
            .children(last);
        v_flex()
            .w_full()
            .gap_1()
            .child(row)
            .when(cant, |el| {
                el.child(small(format!("{name} has no Auto, so it asks first.")))
            })
            .when(decides, |el| {
                el.child(
                    small(format!(
                        "{name} has no setting that makes it ask, so it decides by itself what \
                         to run."
                    ))
                    .text_color(palette::attention()),
                )
            })
            .into_any_element()
    }

    fn render_harness_menu(
        &self,
        slot: Slot,
        pick: Option<&AgentPick>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = pick.map(|pick| pick.harness.clone());
        let label = match &current {
            Some(harness) => AppState::global(cx).harness_name(harness),
            None => ANY_AGENT.into(),
        };
        let this = cx.entity().downgrade();
        let root = self.root.clone();
        Button::new(slot.id("harness"))
            .label(label)
            .ghost()
            .small()
            .dropdown_caret(true)
            .tooltip("Choose the agent")
            .dropdown_menu(move |mut menu, _, cx| {
                if slot == Slot::Issue {
                    let this = this.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new(ANY_AGENT)
                                .checked(current.is_none())
                                .on_click(move |_, _, cx| {
                                    let _ = this
                                        .update(cx, |this, cx| this.choose_agent(slot, None, cx));
                                }),
                        )
                        .separator();
                }
                for choice in AppState::global(cx).harnesses() {
                    let (this, chosen, root) = (this.clone(), choice.clone(), root.clone());
                    menu = menu.item(
                        PopupMenuItem::new(items::harness_label(choice, cx))
                            .checked(current.as_ref() == Some(&choice.id))
                            .on_click(move |_, _, cx| {
                                // So its models can be chosen here.
                                app_state::learn_settings(&chosen, &root, cx);
                                let pick = AgentPick {
                                    harness: chosen.id.clone(),
                                    model: None,
                                    reasoning: None,
                                };
                                let _ = this
                                    .update(cx, |this, cx| this.choose_agent(slot, Some(pick), cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// A menu of what one of the agent's settings can be.
    fn render_pick(
        &self,
        slot: Slot,
        what: &'static str,
        setting: ConfigOption,
        picked: Option<String>,
        cx: &mut Context<Self>,
        with: impl Fn(String) -> AgentPick + Clone + 'static,
    ) -> AnyElement {
        let chosen = picked
            .or_else(|| setting.current_value().map(str::to_string))
            .unwrap_or_default();
        let choices = setting.choices().to_vec();
        let this = cx.entity().downgrade();
        Button::new(slot.id(what))
            .label(setting.choice_label(&chosen))
            .ghost()
            .small()
            .dropdown_caret(true)
            .tooltip(format!("Choose the {}", setting.name.to_lowercase()))
            .dropdown_menu(move |mut menu, _, _| {
                for option in &choices {
                    let (this, with, value) = (this.clone(), with.clone(), option.value.clone());
                    menu = menu.item(
                        PopupMenuItem::new(option.name.clone())
                            .checked(option.value == chosen)
                            .on_click(move |_, _, cx| {
                                let pick = with(value.clone());
                                let _ = this
                                    .update(cx, |this, cx| this.choose_agent(slot, Some(pick), cx));
                            }),
                    );
                }
                menu.max_h(px(420.)).scrollable(true)
            })
            .into_any_element()
    }
}
