//! The CTO's page: what it may learn from, what it learned, and how it did
//! when it was tried.

mod check;
mod records;
mod sources;

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::arch::{self, Layout};
use helm_core::cto::{Around, Kind, Moment, Near, Outcome, Record, Trial, What};
use helm_store::now_ms;

use crate::app_state::{self, AppState};
use crate::arch_canvas::{self, Arrow};
use crate::cto::{Cto, Stage, name_of};
use crate::items::{self, icon};
use crate::ruling_view::{RulingEvent, RulingList};
use crate::theme::palette;

const SIDE_WIDTH: f32 = 460.;
/// How wide a page of text and lists gets.
const PAGE_WIDTH: f32 = 720.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Records,
    Rulings,
    Check,
    Sources,
}

/// What the human can have deleted here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delete {
    Knowledge,
    Log,
}

/// Which records the list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Show {
    All,
    Principles,
    Decisions,
    Conflicts,
}

/// The picture around the selected record.
struct Picture {
    record: u32,
    columns: usize,
    around: Around,
    layout: Layout,
}

pub struct CtoView {
    cto: Entity<Cto>,
    tab: Tab,
    search: Entity<InputState>,
    show: Show,
    /// The records the list shows, in order.
    listed: Vec<u32>,
    selected: Option<u32>,
    stage: arch_canvas::Stage,
    picture: Option<Picture>,
    /// The selected record is being changed, in these.
    editing: bool,
    title: Entity<InputState>,
    choice: Entity<TextareaState>,
    why: Entity<TextareaState>,
    rulings: Entity<RulingList>,
    /// What to delete was pressed once.
    confirms: Option<Delete>,
    /// Why the last thing didn't work.
    problem: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl CtoView {
    pub fn new(cto: Entity<Cto>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the records"));
        let title = cx.new(|cx| InputState::new(window, cx));
        let choice = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8));
        let why = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Why, if there's a reason to know")
        });
        let rulings = {
            let cto = cto.clone();
            cx.new(|cx| RulingList::new(cto, window, cx))
        };
        let subscriptions = vec![
            cx.subscribe(&rulings, |this, _, event: &RulingEvent, cx| match event {
                RulingEvent::OpenRecord(id) => this.select(*id, cx),
            }),
            cx.observe(&cto, |this, _, cx| this.refresh(cx)),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh(cx);
                }
            }),
        ];
        let mut view = Self {
            cto,
            tab: Tab::Records,
            search,
            show: Show::All,
            listed: Vec::new(),
            selected: None,
            stage: arch_canvas::Stage::default(),
            picture: None,
            editing: false,
            title,
            choice,
            why,
            rulings,
            confirms: None,
            problem: None,
            _subscriptions: subscriptions,
        };
        view.refresh(cx);
        view
    }

    /// The page came into view. The first time, that's when Helm looks for
    /// what there is to learn from; nothing leaves this computer for it.
    pub fn opened(&mut self, cx: &mut Context<Self>) {
        self.confirms = None;
        self.cto.update(cx, |cto, cx| {
            if !cto.has_looked() {
                cto.look(cx);
            }
        });
        cx.notify();
    }

    /// Esc: closes the form, then what's selected. False when there was
    /// neither.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if std::mem::take(&mut self.editing) || self.selected.take().is_some() {
            self.problem = None;
            cx.notify();
            return true;
        }
        false
    }

    /// Lists what matches again: something was learned, or typed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        let cto = self.cto.read(cx);
        let known = cto.known();
        let conflicts = known.conflicts();
        let listed = cto
            .search(&query, cx)
            .into_iter()
            .filter(|record| match self.show {
                Show::All => true,
                Show::Principles => record.kind == Kind::Principle,
                Show::Decisions => record.kind == Kind::Decision,
                Show::Conflicts => conflicts
                    .iter()
                    .any(|(a, b)| *a == record.id || *b == record.id),
            })
            .map(|record| record.id)
            .collect();
        self.listed = listed;
        if self.selected.is_some_and(|id| known.get(id).is_none()) {
            self.selected = None;
            self.editing = false;
        }
        self.picture = None;
        cx.notify();
    }

    fn select(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.selected != Some(id) {
            self.stage.fit();
        }
        self.selected = Some(id);
        self.editing = false;
        self.problem = None;
        self.picture = None;
        self.tab = Tab::Records;
        cx.notify();
    }

    #[cfg(feature = "dev-tools")]
    pub fn dev(&mut self, op: &str, rest: &str, window: &mut Window, cx: &mut Context<Self>) {
        match op {
            "records" => self.tab = Tab::Records,
            "check" => self.tab = Tab::Check,
            "rulings" => self.tab = Tab::Rulings,
            "overrule" => {
                let choice = rest.parse().ok();
                self.rulings
                    .update(cx, |rulings, cx| rulings.dev_overrule(choice, window, cx));
            }
            "sources" => self.tab = Tab::Sources,
            "select" => {
                if let Ok(id) = rest.parse() {
                    self.select(id, cx);
                }
            }
            "search" => self.search.update(cx, |search, cx| {
                search.set_value(rest.to_string(), window, cx)
            }),
            "edit" => self.start_editing(window, cx),
            _ => tracing::warn!(op, "unknown HELM_DEV_CTO step"),
        }
        self.refresh(cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let cto = self.cto.read(cx);
        let paused = cto.settings.paused.clone();
        let busy = cto.is_working() || cto.is_reading();
        let known = cto.known().len();
        let line = match (cto.stage(), &paused) {
            _ if cto.is_reading() => "Looking through your sessions".to_string(),
            // There's no header before it's started.
            (Stage::New, _) => String::new(),
            (Stage::Ready, _) => count(known, "record"),
            (_, Some(_)) => "Paused".to_string(),
            (Stage::Learning { done, of }, _) => {
                format!("Learning: {done} of {}", count(of, "moment"))
            }
            (Stage::Checking { done, of }, _) => {
                format!("Checking against questions you've answered: {done} of {of}")
            }
        };
        let conflicts = cto.known().conflicts().len();
        let tab = |tab: Tab, label: String, cx: &mut Context<Self>| {
            let on = self.tab == tab;
            Button::new(SharedString::from(format!("cto-tab-{tab:?}")))
                .label(label)
                .ghost()
                .small()
                .when(on, |button| button.bg(palette::selected()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tab = tab;
                    this.confirms = None;
                    cx.notify();
                }))
        };
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette::hairline())
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .text_xs()
                    .text_color(palette::subtle())
                    .when(busy, |row| {
                        row.child(Spinner::new().with_size(px(12.)).color(palette::running()))
                    })
                    .child(div().min_w_0().truncate().child(line)),
            )
            .child(tab(
                Tab::Records,
                match conflicts {
                    0 => "Records".to_string(),
                    conflicts => format!("Records · {conflicts} to settle"),
                },
                cx,
            ))
            .child(tab(Tab::Rulings, "Rulings".into(), cx))
            .child(tab(Tab::Check, "Check".into(), cx))
            .child(tab(Tab::Sources, "Sources".into(), cx))
            .when(paused.is_some(), |row| {
                row.child(
                    Button::new("cto-resume")
                        .label("Resume")
                        .icon(Icon::new(IconName::Play))
                        .primary()
                        .small()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.cto.update(cx, |cto, cx| cto.resume(cx))
                        })),
                )
            })
            .when(paused.is_none() && busy, |row| {
                row.child(
                    Button::new("cto-pause")
                        .label("Pause")
                        .icon(Icon::new(IconName::Pause))
                        .outline()
                        .small()
                        .tooltip("Stop its agents. What was learned stays.")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.cto.update(cx, |cto, cx| cto.pause("Paused.", cx))
                        })),
                )
            })
            .into_any_element()
    }

    /// What it decided on the boards.
    fn render_rulings(&self, cx: &mut Context<Self>) -> AnyElement {
        let none = self.cto.read(cx).rulings().is_empty();
        let body = v_flex()
            .gap_6()
            .child(self.render_at_work(cx))
            .child(if none {
                small(
                    "What's decided for you on your boards shows here, with why. You can change any of it.",
                )
                .into_any_element()
            } else {
                self.rulings.clone().into_any_element()
            });
        page("cto-rulings", body)
    }

    /// The mode itself: on or off, what it does, and what it never does.
    pub(super) fn render_at_work(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.cto.read(cx).settings.at_work;
        let known = !self.cto.read(cx).known().is_empty();
        let about = if on {
            "On. Agents' questions that your past choices settle, commands that aren't on a \
             board's list, and reviews of finished work are decided for you first. You can \
             overrule any of it."
        } else {
            "Off. When an agent asks something, you decide, and see what you'd likely pick. \
             Switch it on, and what your past choices settle is decided for you."
        };
        h_flex()
            .items_start()
            .gap_4()
            .px_4()
            .py_3()
            .rounded_lg()
            .bg(palette::panel_raised())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text())
                            .child("Delegate"),
                    )
                    .child(small(about))
                    .child(
                        small(
                            "Always yours: merging, pushing, publishing, credentials, money, \
                             security, deleting data, dropping features, and anything hard to undo.",
                        )
                        .text_color(palette::muted()),
                    ),
            )
            .child(
                Switch::new("cto-at-work")
                    .checked(on)
                    .disabled(!known && !on)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.cto.update(cx, |cto, cx| cto.set_at_work(on, cx))
                    })),
            )
            .into_any_element()
    }

    /// Why nothing goes on, under the header.
    fn render_notice(&self, cx: &App) -> Option<AnyElement> {
        let why = self.cto.read(cx).settings.paused.clone()?;
        (why != "Paused.").then(|| {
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
                .child(div().flex_1().min_w_0().child(why))
                .into_any_element()
        })
    }
}

impl Render for CtoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = self.cto.read(cx).settings.started;
        let body = match self.tab {
            _ if !started => self.render_start(cx),
            Tab::Records => self.render_records(cx),
            Tab::Rulings => self.render_rulings(cx),
            Tab::Check => self.render_check(cx),
            Tab::Sources => self.render_sources(cx),
        };
        v_flex()
            .size_full()
            .bg(palette::base())
            .when(started, |page| page.child(self.render_header(cx)))
            .children(self.render_notice(cx))
            .child(body)
    }
}

/// A page of text and lists, which scrolls.
fn page(id: &'static str, body: impl IntoElement) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .max_w(px(PAGE_WIDTH))
                .mx_auto()
                .px_4()
                .py_6()
                .child(body),
        )
        .into_any_element()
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

fn count(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        number => format!("{number} {what}s"),
    }
}

fn ago(at: i64) -> String {
    let since = u64::try_from(now_ms() - at).unwrap_or(0);
    match items::relative_time(Duration::from_millis(since)).as_str() {
        "now" => "just now".into(),
        since => format!("{since} ago"),
    }
}
