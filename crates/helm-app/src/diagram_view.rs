//! One interactive diagram, being tried: its controls, the boxes and arrows
//! they change, the walk through it, and its numbers.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_arch::Loaded;
use helm_core::arch::{
    self, ArchMap, At, Control, ControlKind, Diagram, LABEL_CHARS, Layout, Move, Program, Run,
    Value, View, with_unit,
};

use crate::arch_canvas::{
    Arrow, CAPTION_ZOOM, CAPTIONED_ARROWS, Camera, SIDE_WIDTH, Stage, clip, kind_color, kind_icon,
    placed, stage,
};
use crate::theme::palette;

/// How long the dot takes along an arrow.
const TRAVEL: Duration = Duration::from_millis(650);
const STEP_SHOWS: Duration = Duration::from_millis(1300);
const CHARACTER_SHOWS: Duration = Duration::from_millis(28);
const CHART_HEIGHT: f32 = 72.;

/// How long a step shows while playing: long enough to read it.
pub fn shows_for(text: &str) -> Duration {
    STEP_SHOWS + CHARACTER_SHOWS * text.chars().count() as u32
}

pub enum DiagramEvent {
    /// Show a component on the map.
    ShowComponent(String),
}

/// What's drawn, placed; kept until the columns or the settings change.
struct Scene {
    columns: usize,
    settings: arch::Settings,
    view: View,
    layout: Layout,
}

pub struct DiagramPlayer {
    /// The map its components are on.
    loaded: Arc<Loaded>,
    program: Program,
    run: Run,
    stage: Stage,
    scene: Option<Scene>,
    sliders: HashMap<String, Entity<SliderState>>,
    /// Going on by itself, stopping where the human has to choose.
    playing: bool,
    _next: Option<Task<()>>,
    /// The boxes the last move went between, and how many moves there have
    /// been, so each one's dot is its own.
    travel: Option<(usize, usize)>,
    moves: usize,
    /// Where the mouse is over a chart: which value's, and how far across.
    pointed: Option<(usize, f32)>,
    /// There's room beside the canvas for what's over and under it in the
    /// rail.
    wide: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DiagramEvent> for DiagramPlayer {}

impl DiagramPlayer {
    pub fn new(
        program: Program,
        loaded: Arc<Loaded>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let run = program.start();
        let mut sliders = HashMap::new();
        let mut subscriptions = Vec::new();
        for control in &program.diagram().controls {
            if control.kind != ControlKind::Slider {
                continue;
            }
            let (min, max, step) = control.range();
            let value = run.settings[&control.id].number();
            let state = cx.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(step as f32)
                    .default_value(value as f32)
            });
            let id = control.id.clone();
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |this, _, event: &SliderEvent, window, cx| {
                    if let SliderEvent::Change(value) = event {
                        let value = Value::Number(f64::from(value.end()));
                        this.program.set(&mut this.run, &id, value);
                        this.settle(window, cx);
                    }
                },
            ));
            sliders.insert(control.id.clone(), state);
        }
        Self {
            loaded,
            program,
            run,
            stage: Stage::default(),
            scene: None,
            sliders,
            playing: false,
            _next: None,
            travel: None,
            moves: 0,
            pointed: None,
            wide: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn diagram(&self) -> &Diagram {
        self.program.diagram()
    }

    pub fn set_wide(&mut self, wide: bool, cx: &mut Context<Self>) {
        if self.wide != wide {
            self.wide = wide;
            // Where the picture was put is of no use at another size.
            self.stage.fit();
            cx.notify();
        }
    }

    pub fn set_loaded(&mut self, loaded: &Arc<Loaded>, cx: &mut Context<Self>) {
        if !Arc::ptr_eq(&self.loaded, loaded) {
            self.loaded = loaded.clone();
            cx.notify();
        }
    }

    /// The human changed something: what was about to happen is off.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.travel = None;
        if self.playing {
            self.play_on(window, cx);
        }
        cx.notify();
    }

    fn set(&mut self, id: &str, value: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.program.set(&mut self.run, id, value);
        self.move_sliders(window, cx);
        self.settle(window, cx);
    }

    /// Puts the sliders where the settings are, after something else set them.
    fn move_sliders(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (id, slider) in &self.sliders {
            let value = self.run.settings[id].number() as f32;
            if (slider.read(cx).value().end() - value).abs() > f32::EPSILON {
                slider.update(cx, |slider, cx| slider.set_value(value, window, cx));
            }
        }
    }

    fn take(&mut self, way: &Move, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.run.at;
        self.program.take(&mut self.run, way);
        self.travel = match (here, way.to) {
            (_, At::Step(step)) => self.program.ends(step),
            (Some(At::State(from)), At::State(to)) => Some((from, to)),
            _ => None,
        }
        .filter(|(from, to)| from != to);
        self.moves += 1;
        self.move_sliders(window, cx);
        self.keep_in_view();
        if self.playing {
            self.play_on(window, cx);
        }
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run.back();
        self.pause(window, cx);
    }

    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.program.restart(&mut self.run);
        self.pause(window, cx);
    }

    fn pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.playing = false;
        self._next = None;
        self.travel = None;
        self.move_sliders(window, cx);
        self.keep_in_view();
        cx.notify();
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.program.moves(&self.run).is_empty() {
            // From the end, it's played again.
            self.restart(window, cx);
        }
        self.playing = true;
        self.play_on(window, cx);
        cx.notify();
    }

    /// Lines up the next step, unless it's the end or the human's to choose.
    fn play_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._next = None;
        let Some(At::Step(step)) = self.run.at else {
            self.playing = false;
            return;
        };
        // Round again, it would only play the same for ever.
        if self.run.has_come_round() {
            self.playing = false;
            return;
        }
        match self.program.moves(&self.run).as_slice() {
            [] => self.playing = false,
            [way] => {
                let way = way.clone();
                let read = self.program.step_text(step, &self.run.settings);
                let shows = shows_for(&read);
                self._next = Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(shows).await;
                    let _ = this.update_in(cx, |this, window, cx| this.take(&way, window, cx));
                }));
            }
            // It waits here, and goes on from what's picked.
            _ => {}
        }
    }

    /// Where the walk is, on the canvas.
    fn here(&self) -> Option<(usize, usize)> {
        match self.run.at? {
            At::Step(step) => self.program.ends(step),
            At::State(state) => Some((state, state)),
        }
    }

    /// Both ends of where the walk is.
    fn focus(&self) -> Option<arch::Rect> {
        let (from, to) = self.here()?;
        let nodes = &self.scene.as_ref()?.layout.nodes;
        Some(nodes.get(from)?.union(nodes.get(to)?))
    }

    /// Moves the canvas if the walk has gone out of view.
    fn keep_in_view(&mut self) {
        self.arrange();
        self.stage.reveal();
    }

    fn arrange(&mut self) {
        let columns = self.stage.columns();
        let current = self
            .scene
            .as_ref()
            .is_some_and(|scene| scene.columns == columns && scene.settings == self.run.settings);
        if !current {
            let view = self.program.view(&self.run.settings);
            self.scene = Some(Scene {
                columns,
                settings: self.run.settings.clone(),
                layout: arch::layout(&view, columns),
                view,
            });
        }
        let focus = self.focus();
        if let Some(scene) = &self.scene {
            self.stage.show(&scene.layout, focus);
        }
    }

    /// What it's about, and what can be set.
    fn render_top(&self, cx: &mut Context<Self>) -> AnyElement {
        let diagram = self.diagram();
        let controls: Vec<AnyElement> = diagram
            .controls
            .iter()
            .map(|control| self.render_control(control, cx))
            .collect();
        v_flex()
            .flex_shrink_0()
            .gap_1p5()
            .px_3()
            .py_2()
            .text_xs()
            .child(
                div()
                    .text_color(palette::subtle())
                    .child(diagram.summary.clone()),
            )
            .children(controls)
            .into_any_element()
    }

    fn render_control(&self, control: &Control, cx: &mut Context<Self>) -> AnyElement {
        let label = div()
            .min_w_0()
            .text_color(palette::text())
            .child(control.label.clone());
        let setting = &self.run.settings[&control.id];
        let id = control.id.clone();
        match control.kind {
            ControlKind::Switch => h_flex()
                .gap_2()
                .justify_between()
                .child(label)
                .child(
                    Switch::new(SharedString::from(format!("control-{id}")))
                        .checked(setting.is_on())
                        .color(palette::accent())
                        .accessibility_label(control.label.clone())
                        .xsmall()
                        .on_click(cx.listener(move |this, on: &bool, window, cx| {
                            this.set(&id, Value::Switch(*on), window, cx)
                        })),
                )
                .into_any_element(),
            ControlKind::Slider => {
                let Some(state) = self.sliders.get(&id) else {
                    return div().into_any_element();
                };
                v_flex()
                    .child(
                        h_flex().gap_2().justify_between().child(label).child(
                            div()
                                .flex_shrink_0()
                                .text_color(palette::muted())
                                .child(with_unit(setting.number(), &control.unit)),
                        ),
                    )
                    .child(Slider::new(state).accessibility_label(control.label.clone()))
                    .into_any_element()
            }
            ControlKind::Choice => {
                let options = control.options.iter().map(|option| {
                    let picked = *setting == Value::Text(option.id.clone());
                    let (id, value) = (id.clone(), option.id.clone());
                    div()
                        .id(SharedString::from(format!("control-{id}-{value}")))
                        .px_1p5()
                        .rounded_md()
                        .border_1()
                        .cursor_pointer()
                        .border_color(if picked {
                            palette::accent().opacity(0.6)
                        } else {
                            palette::hairline()
                        })
                        .text_color(if picked {
                            palette::text()
                        } else {
                            palette::muted()
                        })
                        .when(picked, |option| option.bg(palette::accent_soft()))
                        .hover(|style| style.text_color(palette::text()))
                        .child(option.label.clone())
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.set(&id, Value::Text(value.clone()), window, cx)
                        }))
                });
                // On the label's line when there's room for them.
                h_flex()
                    .gap_x_2()
                    .gap_y_1()
                    .flex_wrap()
                    .justify_between()
                    .child(label)
                    .child(h_flex().gap_1().flex_wrap().children(options))
                    .into_any_element()
            }
        }
    }

    fn render_canvas(&self, map: &ArchMap, cx: &mut Context<Self>) -> AnyElement {
        let Some(scene) = &self.scene else {
            return div().into_any_element();
        };
        let camera = self.stage.camera();
        let settings = &self.run.settings;
        let here = self.here();
        let states = self.diagram().start.is_some();
        let ways = self.program.moves(&self.run);
        // The arrows already walked, and those an event can go along now.
        let walked: Vec<(usize, usize)> = self
            .run
            .trail()
            .filter_map(|at| match at {
                At::Step(step) => self.program.ends(step),
                At::State(_) => None,
            })
            .collect();
        let leads = |from: usize, to: usize| -> Vec<&Move> {
            ways.iter()
                .filter(|way| states && here == Some((from, from)) && way.to == At::State(to))
                .collect()
        };

        let arrows: Vec<Arrow> = scene
            .view
            .edges
            .iter()
            .zip(&scene.layout.edges)
            .map(|(edge, route)| {
                let ends = (edge.from, edge.to);
                // One only steps go along always applies.
                let applies = edge.steps.is_empty()
                    || edge
                        .steps
                        .iter()
                        .any(|link| self.program.edge_applies(*link, settings));
                let (color, width) = if !states && here == Some(ends) {
                    (palette::accent(), 2.)
                } else if !leads(edge.from, edge.to).is_empty() {
                    (palette::accent().opacity(0.8), 1.5)
                } else if walked.contains(&ends) {
                    (palette::running().opacity(0.7), 1.25)
                } else if applies {
                    (palette::subtle().opacity(0.5), 1.25)
                } else {
                    (palette::subtle().opacity(0.22), 1.)
                };
                Arrow {
                    points: route.points.clone(),
                    color,
                    width,
                    dashed: !applies,
                }
            })
            .collect();

        let crowded = scene.view.edges.len() > CAPTIONED_ARROWS;
        let mut on_top: Vec<AnyElement> = Vec::new();
        for (index, (edge, route)) in scene.view.edges.iter().zip(&scene.layout.edges).enumerate() {
            let events = leads(edge.from, edge.to);
            let near = !crowded
                || !events.is_empty()
                || here.is_some_and(|(from, to)| [from, to].contains(&edge.from));
            let Some(rect) = route.label.filter(|_| near && camera.zoom >= CAPTION_ZOOM) else {
                continue;
            };
            let caption = placed(rect, camera)
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(palette::panel())
                .text_size(px(10. * camera.zoom))
                .whitespace_nowrap()
                .child(clip(&edge.caption(), LABEL_CHARS));
            on_top.push(match events.as_slice() {
                [way] => {
                    let way = (*way).clone();
                    caption
                        .id(SharedString::from(format!("event-{index}")))
                        .cursor_pointer()
                        .text_color(palette::accent())
                        .hover(|style| style.text_color(palette::text()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if !this.stage.was_dragged() {
                                this.take(&way, window, cx);
                            }
                        }))
                        .into_any_element()
                }
                _ => caption.text_color(palette::subtle()).into_any_element(),
            });
        }
        for (index, rect) in scene.layout.nodes.iter().enumerate() {
            let way = here
                .filter(|_| states)
                .map(|(from, _)| leads(from, index))
                .and_then(|ways| match ways.as_slice() {
                    [way] => Some((*way).clone()),
                    _ => None,
                });
            let current = here.is_some_and(|(from, to)| index == from || index == to);
            on_top.push(self.render_node(map, index, *rect, camera, current, way, cx));
        }
        on_top.extend(self.render_dot(scene, camera));

        stage(
            "diagram-stage",
            |player: &mut Self| &mut player.stage,
            &self.stage,
            arrows,
            on_top,
            cx,
        )
        .min_h(px(150.))
        .into_any_element()
    }

    /// A box. A click takes the event that leads to it, or shows its
    /// component on the map.
    #[allow(clippy::too_many_arguments)]
    fn render_node(
        &self,
        map: &ArchMap,
        index: usize,
        rect: arch::Rect,
        camera: Camera,
        current: bool,
        way: Option<Move>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node = &self.diagram().nodes[index];
        let settings = &self.run.settings;
        let applies = self.program.node_applies(index, settings);
        let (label, detail) = self.program.node_text(index, settings, map);
        let component = node
            .component
            .as_ref()
            .and_then(|id| Some((id.clone(), map.components.get(id)?)));
        let z = camera.zoom;
        let tip: Option<SharedString> = match (&way, &component) {
            (Some(way), _) => Some(way.label.clone().into()),
            (None, Some((_, component))) => Some(
                format!(
                    "{label}\n{}\nClick to see it on the map.",
                    component.summary
                )
                .into(),
            ),
            (None, None) => Some(label.clone().into()),
        };
        let target = component.as_ref().map(|(id, _)| id.clone());
        placed(rect, camera)
            .id(SharedString::from(format!("diagram-node-{index}")))
            .flex()
            .flex_col()
            .justify_center()
            .px(px(8. * z))
            .rounded(px(if self.diagram().start.is_some() {
                // States are rounder than parts.
                23. * z
            } else {
                7. * z
            }))
            .border_1()
            .border_color(if current {
                palette::accent()
            } else if way.is_some() {
                palette::accent().opacity(0.45)
            } else {
                palette::subtle().opacity(0.3)
            })
            // Where the walk is always shows, even as the step ends it.
            .when(!applies && !current, |node| {
                node.border_dashed().opacity(0.4)
            })
            .bg(palette::panel_raised())
            .when(self.diagram().start.is_some(), |node| node.items_center())
            .child(
                h_flex()
                    .max_w_full()
                    .gap(px(5. * z))
                    .text_size(px(12. * z))
                    .line_height(px(16. * z))
                    .text_color(palette::text())
                    .when_some(component.as_ref(), |row, (_, component)| {
                        row.child(
                            Icon::new(kind_icon(component.kind))
                                .size(px(12. * z))
                                .flex_shrink_0()
                                .text_color(kind_color(component.kind)),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(label),
                    ),
            )
            .when(!detail.is_empty(), |node| {
                node.child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(10. * z))
                        .line_height(px(14. * z))
                        .text_color(palette::subtle())
                        .child(detail),
                )
            })
            .when_some(tip, |node, tip| {
                node.when(way.is_some() || target.is_some(), |node| {
                    node.cursor_pointer()
                        .hover(|style| style.bg(palette::selected()))
                })
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if this.stage.was_dragged() {
                        return;
                    }
                    match (&way, &target) {
                        (Some(way), _) => this.take(way, window, cx),
                        (None, Some(id)) => cx.emit(DiagramEvent::ShowComponent(id.clone())),
                        _ => {}
                    }
                }))
            })
            .into_any_element()
    }

    /// The dot that goes along the arrow of the last move, once.
    fn render_dot(&self, scene: &Scene, camera: Camera) -> Option<AnyElement> {
        let ends = self.travel?;
        let edge = scene
            .view
            .edges
            .iter()
            .position(|edge| (edge.from, edge.to) == ends)?;
        let points = scene.layout.edges[edge].points.clone();
        let size = 10. * camera.zoom;
        Some(
            div()
                .absolute()
                .size(px(size))
                .rounded_full()
                .bg(palette::accent())
                .with_animation(
                    ("diagram-dot", self.moves),
                    Animation::new(TRAVEL).with_easing(ease_in_out),
                    move |dot, t| {
                        let (x, y) = arch::along_route(&points, t);
                        dot.left(px(x * camera.zoom + camera.x - size / 2.))
                            .top(px(y * camera.zoom + camera.y - size / 2.))
                            // It's gone when it gets there.
                            .opacity(if t >= 1. { 0. } else { 1. })
                    },
                )
                .into_any_element(),
        )
    }

    /// Under the canvas: the walk, the numbers and what to take from it.
    fn render_below(&self, map: &ArchMap, cx: &mut Context<Self>) -> Option<AnyElement> {
        let walk = self.run.at.map(|at| self.render_walk(map, at, cx));
        let values = self.render_values(cx);
        let notes: Vec<AnyElement> = self
            .program
            .notes(&self.run.settings)
            .into_iter()
            .map(|note| {
                h_flex()
                    .items_start()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        Icon::new(IconName::Info)
                            .size(px(12.))
                            .mt_0p5()
                            .flex_shrink_0()
                            .text_color(palette::subtle()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(palette::muted())
                            .child(note),
                    )
                    .into_any_element()
            })
            .collect();
        if walk.is_none() && values.is_none() && notes.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .id("diagram-below")
                .flex_shrink_0()
                .when(!self.wide, |below| {
                    below.max_h(relative(0.5)).overflow_y_scroll()
                })
                .gap_3()
                .border_t_1()
                .border_color(palette::hairline())
                .p_3()
                .children(walk)
                .children(values)
                .when(!notes.is_empty(), |below| {
                    below.child(v_flex().gap_1().children(notes))
                })
                .into_any_element(),
        )
    }

    fn render_walk(&self, map: &ArchMap, at: At, cx: &mut Context<Self>) -> AnyElement {
        let ways = self.program.moves(&self.run);
        let (heading, text) = match at {
            At::Step(step) => (
                format!("Step {}", self.run.trail().count() + 1),
                self.program.step_text(step, &self.run.settings),
            ),
            At::State(state) => {
                let (label, detail) = self.program.node_text(state, &self.run.settings, map);
                let text = if detail.is_empty() {
                    label
                } else {
                    format!("{label} · {detail}")
                };
                ("Now".to_string(), text)
            }
        };
        let steps = matches!(at, At::Step(_));
        let button = |id: &'static str, name: IconName, tip: &'static str, off: bool| {
            Button::new(id)
                .icon(Icon::new(name))
                .outline()
                .xsmall()
                .tooltip(tip)
                .disabled(off)
        };
        let forward = match ways.as_slice() {
            [way] if steps => Some(way.clone()),
            _ => None,
        };
        let stuck = !self.run.can_go_back();
        let bar = h_flex()
            .gap_1p5()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(heading),
            )
            .child(
                button("walk-restart", IconName::RotateCw, "Start over", stuck).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.restart(window, cx)),
                ),
            )
            .child(
                button("walk-back", IconName::ChevronLeft, "Back", stuck).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.back(window, cx)),
                ),
            )
            .when(steps, |bar| {
                bar.child(if self.playing {
                    button("walk-pause", IconName::Pause, "Pause", false).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.pause(window, cx)),
                    )
                } else {
                    button("walk-play", IconName::Play, "Play", false).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.play(window, cx)),
                    )
                })
                .child(
                    button("walk-on", IconName::ChevronRight, "Next", forward.is_none()).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            if let Some(way) = &forward {
                                this.take(way, window, cx);
                            }
                        }),
                    ),
                )
            });
        // What the human has to pick from: branches, or events.
        let picks: Vec<AnyElement> = if steps && ways.len() < 2 {
            Vec::new()
        } else {
            ways.into_iter()
                .enumerate()
                .map(|(index, way)| {
                    Button::new(("walk-pick", index))
                        .label(way.label.clone())
                        .outline()
                        .xsmall()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.take(&way, window, cx)
                        }))
                        .into_any_element()
                })
                .collect()
        };
        let over = !steps && picks.is_empty();
        v_flex()
            .gap_2()
            .child(bar)
            .child(
                // Room for two lines, so the canvas stays put as it plays.
                div()
                    .when(steps, |text| text.min_h(px(40.)))
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(palette::text())
                    .child(text),
            )
            .when(!picks.is_empty(), |walk| {
                walk.child(h_flex().gap_1p5().flex_wrap().children(picks))
            })
            .when(over, |walk| {
                walk.child(
                    div()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child("Nothing moves it on from here."),
                )
            })
            .into_any_element()
    }

    fn render_values(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let values = &self.diagram().values;
        if values.is_empty() {
            return None;
        }
        let worked = self.program.worked(&self.run.settings);
        let tile = |label: &str, number: f64, unit: &str| {
            v_flex()
                .min_w(px(84.))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text())
                        .child(with_unit(number, unit)),
                )
        };
        let mut plain: Vec<AnyElement> = Vec::new();
        let mut charted: Vec<AnyElement> = Vec::new();
        for (index, (value, number)) in values.iter().zip(worked).enumerate() {
            let tile = tile(&value.label, number, &value.unit);
            match value.over.as_ref().and_then(|over| {
                self.diagram()
                    .controls
                    .iter()
                    .find(|control| control.id == *over)
            }) {
                None => plain.push(tile.into_any_element()),
                Some(over) => charted.push(self.render_chart(index, number, over, tile, cx)),
            }
        }
        Some(
            v_flex()
                .gap_3()
                .when(!plain.is_empty(), |all| {
                    all.child(h_flex().gap_4().flex_wrap().children(plain))
                })
                .children(charted)
                .into_any_element(),
        )
    }

    /// One value across its slider, with a mark where the slider is. Pointing
    /// at it reads it off, and a click puts the slider there.
    fn render_chart(
        &self,
        index: usize,
        number: f64,
        over: &Control,
        tile: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let points = self.program.chart(index, &self.run.settings);
        let (min, max, _) = over.range();
        let unit = self.diagram().values[index].unit.clone();
        let across = |x: f64| ((x - min) / (max - min)) as f32;
        let (low, high) = points.iter().fold((0f64, f64::MIN), |(low, high), (_, y)| {
            (low.min(*y), high.max(*y))
        });
        let span = (high - low).max(f64::EPSILON);
        let up = move |y: f64| ((y - low) / span) as f32;
        let line: Vec<(f32, f32)> = points.iter().map(|(x, y)| (across(*x), up(*y))).collect();
        let now = (
            across(self.run.settings[&over.id].number()),
            up(number.clamp(low, high.max(low))),
        );
        let pointed = self
            .pointed
            .filter(|(chart, _)| *chart == index)
            .and_then(|(_, at)| {
                points
                    .iter()
                    .min_by(|a, b| {
                        let far = |x: f64| (across(x) - at).abs();
                        far(a.0).total_cmp(&far(b.0))
                    })
                    .copied()
            });
        let mark = pointed.map(|(x, y)| (across(x), up(y)));

        let drawn: Rc<Cell<Bounds<Pixels>>> = Rc::default();
        let known = drawn.clone();
        let plot = canvas(
            move |area, _, _| known.set(area),
            move |area, _, window, _| {
                // Room for the marks at the edges.
                let inner = area.inset(px(6.));
                let at = |(x, y): (f32, f32)| {
                    point(
                        inner.left() + inner.size.width * x,
                        inner.bottom() - inner.size.height * y,
                    )
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(inner.left(), inner.bottom()),
                        size(inner.size.width, px(1.)),
                    ),
                    palette::subtle().opacity(0.3),
                ));
                if let Some((x, _)) = mark {
                    let top = at((x, 1.));
                    window.paint_quad(fill(
                        Bounds::new(top, size(px(1.), inner.size.height)),
                        palette::subtle().opacity(0.5),
                    ));
                }
                let mut path = PathBuilder::stroke(px(2.));
                for (index, spot) in line.iter().enumerate() {
                    if index == 0 {
                        path.move_to(at(*spot));
                    } else {
                        path.line_to(at(*spot));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, palette::accent());
                }
                // A ring of the surface keeps a mark apart from the line.
                let mut dot = |spot: (f32, f32), radius: f32, color: Hsla| {
                    for (radius, color) in [(radius + 2., palette::panel()), (radius, color)] {
                        let middle = at(spot);
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    point(middle.x - px(radius), middle.y - px(radius)),
                                    size(px(radius * 2.), px(radius * 2.)),
                                ),
                                color,
                            )
                            .corner_radii(px(radius)),
                        );
                    }
                };
                if let Some(spot) = mark {
                    dot(spot, 3., palette::muted());
                }
                dot(now, 5., palette::accent());
            },
        )
        .size_full();

        let fraction = move |at: Point<Pixels>, area: Bounds<Pixels>| {
            let inner = area.inset(px(6.));
            (f32::from(at.x - inner.left()) / f32::from(inner.size.width).max(1.)).clamp(0., 1.)
        };
        let (moved, pressed) = (drawn.clone(), drawn);
        let id = over.id.clone();
        let end = |x: f64| with_unit(x, &over.unit);
        v_flex()
            .gap_1()
            .child(
                h_flex().items_start().justify_between().child(tile).child(
                    // How high the top of the chart is.
                    div()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(format!("up to {}", with_unit(high, &unit))),
                ),
            )
            .child(
                div()
                    .id(("diagram-chart", index))
                    .h(px(CHART_HEIGHT))
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        this.pointed = Some((index, fraction(event.position, moved.get())));
                        cx.notify();
                    }))
                    .on_hover(cx.listener(|this, over: &bool, _, cx| {
                        if !over && this.pointed.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            let at = f64::from(fraction(event.position, pressed.get()));
                            let value = Value::Number(min + (max - min) * at);
                            this.set(&id, value, window, cx);
                        }),
                    )
                    .child(plot),
            )
            .child(
                h_flex()
                    .justify_between()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(end(min))
                    // What the mouse is over takes the middle.
                    .children(pointed.map(|(x, y)| {
                        div().text_color(palette::text()).child(format!(
                            "{} at {}",
                            with_unit(y, &unit),
                            end(x)
                        ))
                    }))
                    .child(end(max)),
            )
            .into_any_element()
    }
}

impl Render for DiagramPlayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.arrange();
        let loaded = self.loaded.clone();
        if self.wide {
            return div()
                .flex()
                .size_full()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_canvas(&loaded.map, cx)),
                )
                .child(
                    v_flex()
                        .id("diagram-beside")
                        .flex_shrink_0()
                        .w(px(SIDE_WIDTH))
                        .h_full()
                        .overflow_y_scroll()
                        .border_l_1()
                        .border_color(palette::hairline())
                        .child(self.render_top(cx))
                        .children(self.render_below(&loaded.map, cx)),
                );
        }
        v_flex()
            .size_full()
            .child(self.render_top(cx))
            .child(self.render_canvas(&loaded.map, cx))
            .children(self.render_below(&loaded.map, cx))
    }
}
