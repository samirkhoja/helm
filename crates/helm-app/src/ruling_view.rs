//! What the CTO decided, with why, and a way to change it: for one issue
//! beside the board, and for all of them on the CTO's page.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::ProjectId;
use helm_core::cto::{Decided, Matter, Ruled};
use helm_store::now_ms;

use crate::arch_canvas::clip;
use crate::boards::boards;
use crate::cto::{Cto, name_of};
use crate::items;
use crate::theme::palette;

/// The rulings a page shows; older ones stay saved.
const MOST: usize = 100;

pub enum RulingEvent {
    /// A record a ruling rests on was picked.
    OpenRecord(u32),
}

pub struct RulingList {
    cto: Entity<Cto>,
    /// One issue's; all of them without it.
    issue: Option<(ProjectId, u32)>,
    /// The one being changed.
    open: Option<u64>,
    text: Entity<TextareaState>,
    problem: Option<String>,
    /// What came of the last change, when that isn't plain.
    note: Option<String>,
    _watch: Subscription,
}

impl EventEmitter<RulingEvent> for RulingList {}

impl RulingList {
    pub fn new(cto: Entity<Cto>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Why, or what you want instead")
        });
        let watch = cx.observe(&cto, |_, _, cx| cx.notify());
        Self {
            cto,
            issue: None,
            open: None,
            text,
            problem: None,
            note: None,
            _watch: watch,
        }
    }

    pub fn show_issue(&mut self, issue: Option<(ProjectId, u32)>, cx: &mut Context<Self>) {
        if self.issue != issue {
            self.issue = issue;
            self.open = None;
            self.problem = None;
            self.note = None;
        }
        cx.notify();
    }

    /// Whether there's anything to show for the issue.
    pub fn is_empty(&self, cx: &App) -> bool {
        self.shown(cx).is_empty()
    }

    fn shown(&self, cx: &App) -> Vec<Ruled> {
        let rulings = self.cto.read(cx).rulings().iter().rev();
        rulings
            .filter(|ruled| match self.issue {
                // What it left to them shows with the question itself.
                Some(issue) => {
                    (ruled.board, ruled.issue) == issue
                        && !ruled.decision.is_passed()
                        && !ruled.only_suggested
                }
                None => true,
            })
            .take(MOST)
            .cloned()
            .collect()
    }

    fn overrule(
        &mut self,
        ruled: &Ruled,
        choice: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.text.read(cx).value().to_string();
        let Some(boards) = boards(cx) else {
            return;
        };
        let done = boards.update(cx, |boards, cx| boards.overrule(ruled, choice, &text, cx));
        match done {
            Ok(note) => {
                self.open = None;
                self.problem = None;
                self.note = note;
                self.text
                    .update(cx, |text, cx| text.set_value("", window, cx));
            }
            Err(problem) => self.problem = Some(problem),
        }
        cx.notify();
    }

    /// Changes the newest ruling that can be, for trying this out.
    #[cfg(feature = "dev-tools")]
    pub fn dev_overrule(
        &mut self,
        choice: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let newest = self
            .shown(cx)
            .into_iter()
            .find(|ruled| ruled.can_be_overruled());
        match newest {
            Some(ruled) if choice.is_none() => {
                self.open = Some(ruled.id);
                cx.notify();
            }
            Some(ruled) => self.overrule(&ruled, choice, window, cx),
            None => println!("helm-dev: nothing to overrule"),
        }
        if let Some(problem) = &self.problem {
            println!("helm-dev: overruling failed: {problem}");
        }
    }

    fn render_card(&self, ruled: &Ruled, cx: &mut Context<Self>) -> AnyElement {
        let id = ruled.id;
        let whole = self.issue.is_none();
        let mut about = vec![ruled.matter.label().to_string()];
        if whole {
            about.push(format!("T{}", ruled.issue));
            about.push(name_of(&ruled.project));
        }
        about.push(ago(ruled.at));
        if ruled.only_suggested {
            about.push("only a suggestion".into());
        }
        let color = match &ruled.decision.decided {
            _ if ruled.overruled.is_some() => palette::attention(),
            Decided::Passed => palette::subtle(),
            Decided::Refused | Decided::SentBack { .. } => palette::review(),
            _ => palette::success(),
        };
        let what = match &ruled.matter {
            Matter::Question { text, .. } => div().text_sm().child(text.clone()),
            Matter::Command { command, .. } => div()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .child(clip(command, 400)),
            Matter::Review { .. } => div()
                .text_sm()
                .child(format!("T{}: {}", ruled.issue, ruled.issue_title)),
        };
        let points = match &ruled.decision.decided {
            Decided::SentBack { points } => points.clone(),
            _ => Vec::new(),
        };
        let known = self.cto.read(cx).known();
        // Those that are still there: a record can be removed since.
        let records: Vec<(u32, String)> = ruled
            .decision
            .records
            .iter()
            .filter_map(|id| Some((*id, known.get(*id)?.title.clone())))
            .collect();
        let struck = ruled.overruled.is_some();
        v_flex()
            .w_full()
            .gap_1p5()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .border_1()
            .border_color(palette::hairline())
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(div().size(px(7.)).rounded_full().bg(color))
                    .child(div().min_w_0().truncate().child(about.join(" · "))),
            )
            .child(what.text_color(palette::muted()))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if struck {
                        palette::subtle()
                    } else {
                        palette::text()
                    })
                    .when(struck, |line| line.line_through())
                    .child(ruled.outcome()),
            )
            .children(points.into_iter().map(|point| {
                h_flex()
                    .items_start()
                    .gap_2()
                    .text_xs()
                    .text_color(palette::text())
                    .child("•")
                    .child(div().flex_1().min_w_0().child(point))
            }))
            .when_some(ruled.overruled.as_ref(), |card, overruled| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(palette::attention())
                        .child(format!("You changed it: {}", overruled.to)),
                )
            })
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(ruled.decision.why.clone()),
            )
            .when(!records.is_empty(), |card| {
                card.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children(records.into_iter().map(|(record, title)| {
                            Button::new(SharedString::from(format!("ruling-{id}-{record}")))
                                .label(clip(&title, 48))
                                .icon(Icon::new(IconName::Compass))
                                .outline()
                                .xsmall()
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.emit(RulingEvent::OpenRecord(record))
                                }))
                        })),
                )
            })
            .when(ruled.can_be_overruled(), |card| {
                card.child(if self.open == Some(id) {
                    self.render_form(ruled, cx)
                } else {
                    self.render_change(ruled, cx)
                })
            })
            .into_any_element()
    }

    /// The way in: what can be changed about it, in a button.
    fn render_change(&self, ruled: &Ruled, cx: &mut Context<Self>) -> AnyElement {
        let id = ruled.id;
        let button = |label: &'static str, tip: &'static str| {
            Button::new(SharedString::from(format!("overrule-{id}")))
                .label(label)
                .outline()
                .xsmall()
                .tooltip(tip)
        };
        let direct = ruled.clone();
        let button = match (&ruled.matter, &ruled.decision.decided) {
            (Matter::Question { .. }, _) => button("Overrule…", "Its agent hears about it")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open = Some(id);
                    this.problem = None;
                    this.note = None;
                    cx.notify();
                })),
            (_, decided) => match decided {
                Decided::Allowed => button(
                    "Ask me each time",
                    "It has run. From now on, commands like it wait for you.",
                ),
                Decided::Refused => button(
                    "Allow it",
                    "On this project's list from now on. Its agent hears about it.",
                ),
                Decided::SentBack { .. } => button(
                    "Take it as it was",
                    "Stops its agent and brings the work to you",
                ),
                // They look at it themselves and can send it back there.
                _ => return div().into_any_element(),
            }
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.overrule(&direct, None, window, cx)
            })),
        };
        h_flex().child(button).into_any_element()
    }

    /// Another answer to a question.
    fn render_form(&self, ruled: &Ruled, cx: &mut Context<Self>) -> AnyElement {
        let Matter::Question { options, .. } = &ruled.matter else {
            return div().into_any_element();
        };
        let taken = match ruled.decision.decided {
            Decided::Picked { option } => Some(option),
            _ => None,
        };
        let typed = !self.text.read(cx).value().trim().is_empty();
        let id = ruled.id;
        v_flex()
            .gap_2()
            .pt_1()
            .child(small("What do you want instead?"))
            .children(
                options
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| Some(*at) != taken)
                    .map(|(at, option)| {
                        let ruled = ruled.clone();
                        h_flex().child(
                            Button::new(SharedString::from(format!("instead-{id}-{at}")))
                                .label(clip(&option.label, 60))
                                .outline()
                                .small()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.overrule(&ruled, Some(at), window, cx)
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(palette::hairline())
                    .bg(palette::base())
                    .text_sm()
                    .child(Textarea::new(&self.text).appearance(false)),
            )
            .children(self.problem.as_ref().map(|problem| {
                div()
                    .text_xs()
                    .text_color(palette::danger())
                    .child(problem.clone())
            }))
            .child({
                let ruled = ruled.clone();
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("instead-{id}-typed")))
                            .label("Answer with this")
                            .outline()
                            .small()
                            .disabled(!typed)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.overrule(&ruled, None, window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("instead-{id}-cancel")))
                            .label("Leave it")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.open = None;
                                this.problem = None;
                                cx.notify();
                            })),
                    )
            })
            .into_any_element()
    }
}

impl Render for RulingList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        let failed = self.problem.clone().filter(|_| self.open.is_none());
        v_flex()
            .w_full()
            .gap_2()
            .children(
                failed.map(|problem| div().text_xs().text_color(palette::danger()).child(problem)),
            )
            .children(self.note.clone().map(small))
            .children(
                shown
                    .iter()
                    .map(|ruled| self.render_card(ruled, cx))
                    .collect::<Vec<_>>(),
            )
    }
}

fn small(text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .text_xs()
        .text_color(palette::subtle())
        .child(text.into())
}

fn ago(at: i64) -> String {
    let since = u64::try_from(now_ms() - at).unwrap_or(0);
    match items::relative_time(Duration::from_millis(since)).as_str() {
        "now" => "just now".into(),
        since => format!("{since} ago"),
    }
}
