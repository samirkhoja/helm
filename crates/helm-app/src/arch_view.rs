//! The rail's Arch tab: the repository's architecture as a map you can move
//! around in, flows that light up on it step by step, and the decisions
//! agents made.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_arch::Loaded;
use helm_core::ThreadId;
use helm_core::arch::{
    self, ArchMap, Curve, Decision, Diagram, LABEL_CHARS, Layout, Program, View,
};
use helm_store::now_ms;

use crate::app_state::AppState;
use crate::arch::{ArchState, Architecture, architecture};
use crate::arch_canvas::{
    Arrow, CAPTION_ZOOM, CAPTIONED_ARROWS, Camera, SIDE_WIDTH, Stage, clip, kind_color, kind_icon,
    placed, stage,
};
use crate::diagram_view::{DiagramEvent, DiagramPlayer, shows_for};
use crate::items::{self, icon};
use crate::theme::palette;

pub enum ArchEvent {
    /// Have an agent map the repository.
    Map,
    OpenFile(String),
    /// Look for a file in a folder.
    OpenFolder(String),
    OpenThread(ThreadId),
    /// Start a message for the human to finish: in this thread, else in the
    /// one that's open.
    Write {
        thread: Option<ThreadId>,
        text: String,
    },
    /// Fill the window, or go back to the rail.
    Full(bool),
}

/// How wide a list gets when it has the window, to stay easy to read.
const LIST_WIDTH: f32 = 760.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Map,
    Diagrams,
    Decisions,
}

/// The diagram that's open: ready to try, or why it can't be.
struct Open {
    id: String,
    diagram: Diagram,
    player: Result<Entity<DiagramPlayer>, Vec<String>>,
    _events: Option<Subscription>,
}

/// What the map shows, placed; kept until one of the first four changes.
struct Scene {
    loaded: Arc<Loaded>,
    level: Option<String>,
    flow: Option<String>,
    columns: usize,
    view: View,
    layout: Layout,
}

impl Scene {
    /// Where a box is.
    fn rect(&self, id: &str) -> Option<arch::Rect> {
        self.layout.nodes.get(self.view.node(id)?).copied()
    }
}

pub struct ArchPanel {
    folder: PathBuf,
    /// The folder is the project's own, where a map can be started.
    own: bool,
    /// It fills the window: what's under the map in the rail is beside it.
    full: bool,
    arch: Entity<Architecture>,
    /// Threads that can be opened from a decision.
    threads: HashSet<ThreadId>,
    page: Page,
    /// The component whose inside shows; `None` is the top.
    level: Option<String>,
    selected: Option<String>,
    /// The flow being stepped through, and the step.
    flow: Option<(String, usize)>,
    /// The next step's turn, while it plays.
    playing: Option<Task<()>>,
    /// The diagram that's open, and what was made to show it.
    diagram: Option<String>,
    open: Option<Open>,
    /// Decisions about this component only.
    about: Option<String>,
    expanded: HashSet<String>,
    stage: Stage,
    scene: Option<Scene>,
    _watch: Subscription,
}

impl EventEmitter<ArchEvent> for ArchPanel {}

impl ArchPanel {
    pub fn new(folder: PathBuf, own: bool, cx: &mut Context<Self>) -> Self {
        let arch = architecture(cx);
        arch.update(cx, |arch, cx| arch.refresh(&folder, cx));
        let watch = cx.observe(&arch, |_, _, cx| cx.notify());
        Self {
            folder,
            own,
            full: false,
            arch,
            threads: HashSet::new(),
            page: Page::Map,
            level: None,
            selected: None,
            flow: None,
            playing: None,
            diagram: None,
            open: None,
            about: None,
            expanded: HashSet::new(),
            stage: Stage::default(),
            scene: None,
            _watch: watch,
        }
    }

    /// It has the window to itself now, or is back in the rail.
    pub fn set_full(&mut self, full: bool, cx: &mut Context<Self>) {
        if self.full != full {
            self.full = full;
            // Where the picture was put is of no use at another size.
            self.stage.fit();
            cx.notify();
        }
    }

    /// Which threads are there to open.
    pub fn set_threads(&mut self, threads: HashSet<ThreadId>, cx: &mut Context<Self>) {
        if self.threads != threads {
            self.threads = threads;
            cx.notify();
        }
    }

    /// Shows a level of the map from its start.
    fn go_to(&mut self, level: Option<String>, cx: &mut Context<Self>) {
        self.level = level;
        self.selected = None;
        self.leave_flow();
        self.stage.fit();
        cx.notify();
    }

    fn leave_flow(&mut self) {
        self.flow = None;
        self.playing = None;
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        let rect = self.scene.as_ref().and_then(|scene| scene.rect(&id));
        self.selected = Some(id);
        self.stage.hold(rect);
        cx.notify();
    }

    fn deselect(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.stage.release();
        cx.notify();
    }

    /// Shows a component where it is on the map.
    fn show_component(&mut self, map: &ArchMap, id: &str, cx: &mut Context<Self>) {
        self.page = Page::Map;
        self.go_to(map.parent(id).map(str::to_string), cx);
        self.selected = Some(id.to_string());
    }

    fn start_flow(&mut self, map: &ArchMap, id: &str, cx: &mut Context<Self>) {
        let Some(flow) = map.flows.get(id) else {
            return;
        };
        self.go_to(arch::flow_level(map, flow).map(str::to_string), cx);
        self.flow = Some((id.to_string(), 0));
    }

    /// Goes to a step of the flow, and on from there by itself if `playing`.
    fn go_to_step(&mut self, step: usize, playing: bool, cx: &mut Context<Self>) {
        self.playing = None;
        let Some((id, at)) = &mut self.flow else {
            return;
        };
        *at = step;
        let id = id.clone();
        cx.notify();
        let shows = playing
            .then(|| self.loaded(cx))
            .flatten()
            .and_then(|loaded| {
                let steps = &loaded.map.flows.get(&id)?.steps;
                (step + 1 < steps.len()).then(|| shows_for(&steps[step].label))
            });
        if let Some(shows) = shows {
            self.playing = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(shows).await;
                let _ = this.update(cx, |this, cx| {
                    if this.flow == Some((id, step)) {
                        this.go_to_step(step + 1, true, cx);
                    }
                });
            }));
        }
    }

    /// Forgets what's no longer on the map, and places what is.
    fn arrange(&mut self, loaded: &Arc<Loaded>) {
        let map = &loaded.map;
        let known = |id: &String| map.components.contains_key(id);
        self.level = self.level.take().filter(known);
        self.selected = self.selected.take().filter(known);
        self.about = self.about.take().filter(known);
        self.flow = self.flow.take().and_then(|(id, step)| {
            let steps = map.flows.get(&id)?.steps.len();
            (steps > 0).then(|| (id, step.min(steps - 1)))
        });
        if self.flow.is_none() {
            self.playing = None;
        }
        let columns = self.stage.columns();
        let flow = self.flow.as_ref().map(|(id, _)| id.clone());
        if let Some(scene) = &self.scene
            && Arc::ptr_eq(&scene.loaded, loaded)
            && scene.level == self.level
            && scene.flow == flow
            && scene.columns == columns
        {
            let selected = self.selected.as_ref().and_then(|id| scene.rect(id));
            self.stage.show(&scene.layout, selected);
            return;
        }
        let view = arch::view(
            map,
            self.level.as_deref(),
            flow.as_ref().and_then(|id| map.flows.get(id)),
        );
        let scene = Scene {
            loaded: loaded.clone(),
            level: self.level.clone(),
            flow,
            columns,
            layout: arch::layout(&view, columns),
            view,
        };
        let selected = self.selected.as_ref().and_then(|id| scene.rect(id));
        self.stage.show(&scene.layout, selected);
        self.scene = Some(scene);
    }

    fn render_header(&self, loaded: &Loaded, cx: &mut Context<Self>) -> AnyElement {
        let unreviewed = self.arch.read(cx).unreviewed(&self.folder);
        let tab = |id: &'static str, label: &'static str, page: Page, count: usize| {
            let selected = self.page == page;
            h_flex()
                .id(id)
                .gap_1p5()
                .px_2()
                .py_1()
                .rounded_md()
                .text_xs()
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if selected {
                    palette::text()
                } else {
                    palette::subtle()
                })
                .when(selected, |tab| tab.bg(palette::selected()))
                .hover(|style| style.text_color(palette::text()))
                .child(label)
                .when(count > 0, |tab| tab.child(count_badge(count)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.page == page {
                        // Again: from one diagram back to all of them.
                        this.diagram = None;
                    }
                    this.page = page;
                    this.about = None;
                    cx.notify();
                }))
        };
        let count = loaded.problems.len();
        let mut listed = loaded.problems.clone();
        listed.truncate(6);
        if count > listed.len() {
            listed.push(format!("…and {} more", count - listed.len()));
        }
        let listed = SharedString::from(listed.join("\n"));
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(palette::hairline())
            .child(tab("arch-page-map", "Map", Page::Map, 0))
            .child(tab("arch-page-diagrams", "Diagrams", Page::Diagrams, 0))
            .child(tab(
                "arch-page-decisions",
                "Decisions",
                Page::Decisions,
                unreviewed,
            ))
            .child(div().flex_1())
            .when(count > 0, |row| {
                row.child(
                    h_flex()
                        .debug_selector(|| "arch-problems".into())
                        .id("arch-problems")
                        .gap_1()
                        .pr_1()
                        .text_xs()
                        .text_color(palette::attention())
                        .child(Icon::new(IconName::TriangleAlert).size(px(12.)))
                        .child(count.to_string())
                        .tooltip(move |window, cx| {
                            Tooltip::new(format!(
                                "{count} to fix. Agents see this list too:\n{listed}"
                            ))
                            .build(window, cx)
                        }),
                )
            })
            .child(self.render_full_button(cx))
            .into_any_element()
    }

    fn render_full_button(&self, cx: &mut Context<Self>) -> Button {
        let full = self.full;
        let (icon, tip) = if full {
            (IconName::Shrink, "Back to the rail (Esc)")
        } else {
            (IconName::Expand, "Full screen")
        };
        Button::new("arch-full")
            .icon(Icon::new(icon))
            .ghost()
            .xsmall()
            .tooltip(tip)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(ArchEvent::Full(!full))))
    }

    /// Where on the map this is, when it isn't the top.
    fn render_breadcrumb(&self, map: &ArchMap, cx: &mut Context<Self>) -> Option<AnyElement> {
        let level = self.level.as_deref()?;
        let mut line: Vec<(Option<String>, SharedString)> = map
            .lineage(level)
            .into_iter()
            .map(|id| (Some(id.to_string()), name_of(map, id)))
            .collect();
        line.push((None, "All".into()));
        line.reverse();
        let last = line.len() - 1;
        let crumbs = line.into_iter().enumerate().map(|(index, (level, name))| {
            let here = index == last;
            h_flex()
                .gap_1()
                .min_w_0()
                .when(index > 0, |crumb| {
                    crumb.child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(11.))
                            .text_color(palette::subtle()),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("arch-crumb-{index}")))
                        .min_w_0()
                        .truncate()
                        .text_color(if here {
                            palette::text()
                        } else {
                            palette::muted()
                        })
                        .when(!here, |crumb| {
                            crumb
                                .cursor_pointer()
                                .hover(|style| style.text_color(palette::accent()))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.go_to(level.clone(), cx)
                                }))
                        })
                        .child(name),
                )
        });
        Some(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .px_3()
                .py_1p5()
                .text_xs()
                .children(crumbs)
                .into_any_element(),
        )
    }

    fn render_map(&mut self, loaded: &Arc<Loaded>, cx: &mut Context<Self>) -> AnyElement {
        self.arrange(loaded);
        let camera = self.stage.camera();
        let map = &loaded.map;
        let Some(scene) = &self.scene else {
            return div().into_any_element();
        };
        let step = self
            .flow
            .as_ref()
            .and_then(|(id, step)| Some((map.flows.get(id)?, *step)));
        let ends =
            step.and_then(|(flow, step)| arch::step_ends(map, self.level.as_deref(), flow, step));
        let selected = self.selected.as_deref().and_then(|id| scene.view.node(id));

        // Each arrow's look: the step or the selection stands out, and the
        // rest steps back for it.
        let looks: Vec<(Hsla, f32)> = scene
            .view
            .edges
            .iter()
            .map(|edge| match (step, selected) {
                (Some((_, step)), _) if edge.steps.contains(&step) => (palette::accent(), 2.),
                (Some(_), _) if !edge.steps.is_empty() => (palette::running().opacity(0.6), 1.25),
                (Some(_), _) => (palette::subtle().opacity(0.14), 1.),
                (None, Some(node)) if edge.from == node || edge.to == node => {
                    (palette::accent(), 1.5)
                }
                (None, Some(_)) => (palette::subtle().opacity(0.2), 1.),
                (None, None) => (palette::subtle().opacity(0.55), 1.25),
            })
            .collect();
        let arrows: Vec<Arrow> = scene
            .layout
            .edges
            .iter()
            .zip(&looks)
            .map(|(route, (color, width))| Arrow {
                points: route.points.clone(),
                color: *color,
                width: *width,
                dashed: false,
            })
            .collect();

        let nodes: Vec<AnyElement> = scene
            .view
            .nodes
            .iter()
            .zip(&scene.layout.nodes)
            .enumerate()
            .map(|(index, (node, rect))| {
                let look = NodeLook {
                    selected: selected == Some(index)
                        || ends.is_some_and(|(from, to)| node.id == from || node.id == to),
                    dimmed: step.is_some()
                        && !ends.is_some_and(|(from, to)| node.id == from || node.id == to),
                    outside: node.outside,
                    gone: loaded.gone.contains(&node.id),
                };
                self.render_node(map, &node.id, *rect, camera, look, cx)
            })
            .collect();
        let captions: Vec<AnyElement> = scene
            .view
            .edges
            .iter()
            .zip(&scene.layout.edges)
            .filter_map(|(edge, route)| {
                if let Some((_, step)) = step {
                    return (!edge.steps.is_empty())
                        .then(|| step_badge(&edge.steps, step, &route.points, camera));
                }
                let near = match selected {
                    Some(node) => edge.from == node || edge.to == node,
                    None => scene.view.edges.len() <= CAPTIONED_ARROWS,
                };
                let rect = route
                    .label
                    .filter(|_| near && camera.zoom >= CAPTION_ZOOM)?;
                Some(
                    placed(rect, camera)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(palette::panel())
                        .text_size(px(10. * camera.zoom))
                        .text_color(palette::subtle())
                        .whitespace_nowrap()
                        .child(clip(&edge.caption(), LABEL_CHARS))
                        .into_any_element(),
                )
            })
            .collect();

        stage(
            "arch-map",
            |panel: &mut Self| &mut panel.stage,
            &self.stage,
            arrows,
            captions.into_iter().chain(nodes).collect(),
            cx,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            // The empty part of the map: let go of what's selected.
            if !this.stage.was_dragged() && this.selected.is_some() {
                this.deselect(cx);
            }
        }))
        .into_any_element()
    }

    fn render_node(
        &self,
        map: &ArchMap,
        id: &str,
        rect: arch::Rect,
        camera: Camera,
        look: NodeLook,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(component) = map.components.get(id) else {
            return div().into_any_element();
        };
        let inside = map.children(Some(id)).count();
        let detail = if look.gone {
            "files are gone".to_string()
        } else if look.outside {
            match map.parent(id) {
                Some(parent) => format!("in {}", name_of(map, parent)),
                None => "outside".into(),
            }
        } else if inside > 0 {
            format!("{} · {inside} inside", component.kind.label())
        } else {
            component.kind.label().to_string()
        };
        let waiting = self.waiting_about(map, id, cx);
        let border = if look.selected {
            palette::accent()
        } else if look.gone {
            palette::danger().opacity(0.7)
        } else {
            palette::subtle().opacity(0.3)
        };
        let z = camera.zoom;
        // With the name, which a box may have to cut short.
        let summary = SharedString::from(format!("{}\n{}", component.name, component.summary));
        let target = id.to_string();
        let level = map.parent(id).map(str::to_string);
        placed(rect, camera)
            .id(SharedString::from(format!("arch-node-{id}")))
            .flex()
            .flex_col()
            .justify_center()
            .px(px(8. * z))
            .rounded(px(7. * z))
            .border_1()
            .border_color(border)
            .when(look.gone, |node| node.border_dashed())
            .bg(if look.outside {
                palette::panel()
            } else {
                palette::panel_raised()
            })
            .when(look.dimmed, |node| node.opacity(0.4))
            .cursor_pointer()
            .hover(|style| style.bg(palette::selected()))
            .child(
                h_flex()
                    .gap(px(5. * z))
                    .text_size(px(12. * z))
                    .line_height(px(16. * z))
                    .text_color(if look.outside {
                        palette::muted()
                    } else {
                        palette::text()
                    })
                    .child(
                        Icon::new(kind_icon(component.kind))
                            .size(px(12. * z))
                            .flex_shrink_0()
                            .text_color(kind_color(component.kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(component.name.clone()),
                    )
                    .when(waiting > 0, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .size(px(6. * z))
                                .rounded_full()
                                .bg(palette::attention()),
                        )
                    }),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(10. * z))
                    .line_height(px(14. * z))
                    .text_color(palette::subtle())
                    .child(detail),
            )
            // The card below says it when it's selected.
            .when(!look.selected, |node| {
                node.tooltip(move |window, cx| Tooltip::new(summary.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if this.stage.was_dragged() {
                    return;
                }
                if event.click_count() >= 2 && inside > 0 {
                    this.go_to(Some(target.clone()), cx);
                    return;
                }
                if event.click_count() >= 2 && look.outside {
                    this.go_to(level.clone(), cx);
                }
                // A look at one component ends a flow.
                this.leave_flow();
                this.select(target.clone(), cx);
            }))
            .into_any_element()
    }

    /// Decisions about a component, or anything inside it, that wait for the
    /// human.
    fn waiting_about(&self, map: &ArchMap, id: &str, cx: &App) -> usize {
        let arch = self.arch.read(cx);
        decisions_in(map, id)
            .iter()
            .filter(|(decision, _)| arch.is_unreviewed(decision))
            .count()
    }

    /// What goes with the map: the flow's step, the selected component, or
    /// the flows there are.
    fn render_details(&self, map: &ArchMap, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((id, step)) = &self.flow {
            self.render_step(map, id, *step, cx)
        } else if let Some(id) = &self.selected {
            self.render_component(map, id, cx)
        } else if !map.flows.is_empty() {
            Some(self.render_flows(map, cx))
        } else {
            None
        }
    }

    /// The details beside the map. They're always there, so that the map
    /// stays as it is when something is selected.
    fn render_beside(&self, map: &ArchMap, cx: &mut Context<Self>) -> AnyElement {
        let content = self.render_details(map, cx).unwrap_or_else(|| {
            div()
                .text_xs()
                .text_color(palette::subtle())
                .child("Select a part to see what it does, its files and the decisions about it.")
                .into_any_element()
        });
        div()
            .id("arch-beside")
            .flex_shrink_0()
            .w(px(SIDE_WIDTH))
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(palette::hairline())
            .p_4()
            .child(content)
            .into_any_element()
    }

    /// The details under the map.
    fn render_below(&self, map: &ArchMap, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content = self.render_details(map, cx)?;
        Some(
            div()
                .id("arch-below")
                .flex_shrink_0()
                .max_h(relative(0.5))
                .overflow_y_scroll()
                .border_t_1()
                .border_color(palette::hairline())
                .p_3()
                .child(content)
                .into_any_element(),
        )
    }

    fn render_flows(&self, map: &ArchMap, cx: &mut Context<Self>) -> AnyElement {
        let flows = map.flows.iter().map(|(id, flow)| {
            let id = id.clone();
            Button::new(SharedString::from(format!("arch-flow-{id}")))
                .label(flow.title.clone())
                .icon(Icon::new(IconName::Route))
                .outline()
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(loaded) = this.loaded(cx) {
                        this.start_flow(&loaded.map, &id, cx);
                    }
                }))
        });
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child("Step through a flow"),
            )
            .child(h_flex().gap_1p5().flex_wrap().children(flows))
            .into_any_element()
    }

    fn render_step(
        &self,
        map: &ArchMap,
        id: &str,
        step: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let flow = map.flows.get(id)?;
        let shown = flow.steps.get(step)?;
        let count = flow.steps.len();
        let go = |id: &'static str, name: IconName, tip: &'static str, to: Option<usize>| {
            Button::new(id)
                .icon(Icon::new(name))
                .outline()
                .xsmall()
                .tooltip(tip)
                .disabled(to.is_none())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(to) = to {
                        this.go_to_step(to, false, cx);
                    }
                }))
        };
        Some(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child(format!("{} · {} of {count}", flow.title, step + 1)),
                        )
                        .child(go(
                            "arch-step-back",
                            IconName::ChevronLeft,
                            "Previous step",
                            step.checked_sub(1),
                        ))
                        .child({
                            let (name, tip) = if self.playing.is_some() {
                                (IconName::Pause, "Pause")
                            } else {
                                (IconName::Play, "Play")
                            };
                            let play = self.playing.is_none();
                            // From the end, it's played again.
                            let from = if step + 1 < count { step } else { 0 };
                            Button::new("arch-step-play")
                                .icon(Icon::new(name))
                                .outline()
                                .xsmall()
                                .tooltip(tip)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let to = if play { from } else { step };
                                    this.go_to_step(to, play, cx);
                                }))
                        })
                        .child(go(
                            "arch-step-on",
                            IconName::ChevronRight,
                            "Next step",
                            Some(step + 1).filter(|next| *next < count),
                        ))
                        .child(close_button("arch-flow-close", "Leave the flow").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.leave_flow();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    // Always room for two lines, so the map stays put from
                    // step to step.
                    div()
                        .min_h(px(40.))
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(palette::text())
                        .child(shown.label.clone()),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(palette::muted())
                        .child(name_of(map, &shown.from))
                        .when(shown.from != shown.to, |row| {
                            row.child(Icon::new(IconName::ArrowRight).size(px(11.)))
                                .child(name_of(map, &shown.to))
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_component(
        &self,
        map: &ArchMap,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let component = map.components.get(id)?;
        let inside = map.children(Some(id)).count();
        let paths: Vec<AnyElement> = component
            .paths
            .iter()
            .map(|path| self.render_path(path, cx))
            .collect();
        let links: Vec<AnyElement> = self
            .scene
            .as_ref()
            .and_then(|scene| Some((&scene.view, scene.view.node(id)?)))
            .map(|(view, node)| {
                view.edges
                    .iter()
                    .filter(|edge| edge.from == node || edge.to == node)
                    .map(|edge| {
                        let out = edge.from == node;
                        let other = &view.nodes[if out { edge.to } else { edge.from }].id;
                        self.render_link(map, other, out, &edge.labels, cx)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let diagrams: Vec<AnyElement> = map
            .diagrams_about(id)
            .into_iter()
            .map(|(id, diagram)| {
                let target = id.to_string();
                Button::new(SharedString::from(format!("arch-component-diagram-{id}")))
                    .label(diagram.title.clone())
                    .icon(Icon::new(IconName::Play))
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.page = Page::Diagrams;
                        this.diagram = Some(target.clone());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let decisions = decisions_in(map, id);
        let waiting = self.waiting_about(map, id, cx);
        let (into, about) = (id.to_string(), id.to_string());
        Some(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Icon::new(kind_icon(component.kind))
                                .size(px(14.))
                                .text_color(kind_color(component.kind)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text())
                                .child(component.name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(palette::subtle())
                                .child(component.kind.label()),
                        )
                        .child(div().flex_1())
                        .when(inside > 0, |row| {
                            row.child(
                                Button::new("arch-open-inside")
                                    .label(format!("Open · {inside} inside"))
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.go_to(Some(into.clone()), cx)
                                    })),
                            )
                        })
                        .child(close_button("arch-component-close", "Close").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.deselect(cx)),
                        )),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette::muted())
                        .child(component.summary.clone()),
                )
                .when(!paths.is_empty(), |card| {
                    card.child(h_flex().gap_1().flex_wrap().children(paths))
                })
                .when(!links.is_empty(), |card| {
                    card.child(v_flex().gap_0p5().children(links))
                })
                .when(!diagrams.is_empty(), |card| {
                    card.child(h_flex().gap_1p5().flex_wrap().children(diagrams))
                })
                .when(!decisions.is_empty(), |card| {
                    let count = decisions.len();
                    let plural = if count == 1 { "" } else { "s" };
                    card.child(
                        h_flex()
                            .id("arch-component-decisions")
                            .gap_1p5()
                            .text_xs()
                            .text_color(palette::accent())
                            .cursor_pointer()
                            .hover(|style| style.text_color(palette::text()))
                            .child(format!("{count} decision{plural}"))
                            .when(waiting > 0, |row| row.child(count_badge(waiting)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.page = Page::Decisions;
                                this.about = Some(about.clone());
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// A file or folder of a component's. One outside the project's folder
    /// (the project can be part of a repository) is only named.
    fn render_path(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let arch = self.arch.read(cx);
        let inner = arch.path_in(&self.folder, path);
        let folder = self.folder.clone();
        let chip = div()
            .id(SharedString::from(format!("arch-path-{path}")))
            .max_w_full()
            .truncate()
            .px_1p5()
            .rounded_sm()
            .bg(palette::base())
            .text_xs()
            .text_color(palette::muted())
            .child(path.to_string());
        let Some(inner) = inner else {
            return chip.into_any_element();
        };
        chip.cursor_pointer()
            .hover(|style| style.text_color(palette::accent()))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(if folder.join(&inner).is_dir() {
                    ArchEvent::OpenFolder(inner.clone())
                } else {
                    ArchEvent::OpenFile(inner.clone())
                });
            }))
            .into_any_element()
    }

    /// One line on what a component has to do with another.
    fn render_link(
        &self,
        map: &ArchMap,
        other: &str,
        out: bool,
        labels: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = other.to_string();
        h_flex()
            .gap_1p5()
            .text_xs()
            .child(
                Icon::new(if out {
                    IconName::ArrowRight
                } else {
                    IconName::ArrowLeft
                })
                .size(px(11.))
                .flex_shrink_0()
                .text_color(palette::subtle()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("arch-link-{out}-{other}")))
                    .flex_shrink_0()
                    .text_color(palette::text())
                    .cursor_pointer()
                    .hover(|style| style.text_color(palette::accent()))
                    .child(name_of(map, other))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select(target.clone(), cx)
                    })),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(palette::subtle())
                    .child(labels.join(", ")),
            )
            .into_any_element()
    }

    fn loaded(&self, cx: &App) -> Option<Arc<Loaded>> {
        match self.arch.read(cx).state(&self.folder) {
            ArchState::Tracked(loaded) => Some(loaded),
            _ => None,
        }
    }

    /// The diagrams there are, or the one that's open.
    fn render_diagrams(
        &mut self,
        loaded: &Arc<Loaded>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let map = &loaded.map;
        let known = |id: &String| map.diagrams.contains_key(id);
        self.diagram = self.diagram.take().filter(known);
        if let Some(id) = self.diagram.clone() {
            return self.render_open_diagram(loaded, &id, window, cx);
        }
        self.open = None;
        let ask = Button::new("arch-ask-diagram")
            .label("Ask for a diagram…")
            .icon(Icon::new(IconName::Sparkles))
            .outline()
            .small()
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.emit(ArchEvent::Write {
                    thread: None,
                    text: "Make an interactive diagram of ".into(),
                })
            }));
        if map.diagrams.is_empty() {
            return empty(
                IconName::Workflow,
                "No diagrams yet",
                "Ask an agent how something behaves, and it can answer with a diagram to try: \
                 change a setting, take a branch, or move it from state to state.",
            )
            .child(ask)
            .into_any_element();
        }
        let cards: Vec<AnyElement> = map
            .diagrams
            .iter()
            .map(|(id, diagram)| {
                let target = id.clone();
                v_flex()
                    .id(SharedString::from(format!("arch-diagram-{id}")))
                    .gap_1()
                    .p_2p5()
                    .rounded_md()
                    .border_1()
                    .border_color(palette::hairline())
                    .bg(palette::panel_raised())
                    .cursor_pointer()
                    .hover(|style| style.bg(palette::selected()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.diagram = Some(target.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(diagram.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette::muted())
                            .child(diagram.summary.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette::subtle())
                            .child(what_it_has(diagram)),
                    )
                    .into_any_element()
            })
            .collect();
        items::rail_scroll(
            "arch-diagrams",
            self.list()
                .children(cards)
                .child(h_flex().pt_1().child(ask)),
        )
        .into_any_element()
    }

    fn render_open_diagram(
        &mut self,
        loaded: &Arc<Loaded>,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let diagram = &loaded.map.diagrams[id];
        // An agent may have changed it since.
        if self
            .open
            .as_ref()
            .is_none_or(|open| open.id != id || open.diagram != *diagram)
        {
            let player = Program::new(diagram).map(|program| {
                cx.new(|cx| DiagramPlayer::new(program, loaded.clone(), window, cx))
            });
            let events = player.as_ref().ok().map(|player| {
                cx.subscribe(player, |this, _, event: &DiagramEvent, cx| match event {
                    DiagramEvent::ShowComponent(id) => {
                        if let Some(loaded) = this.loaded(cx) {
                            this.show_component(&loaded.map, id, cx);
                        }
                    }
                })
            });
            self.open = Some(Open {
                id: id.to_string(),
                diagram: diagram.clone(),
                player,
                _events: events,
            });
        }
        let title = diagram.title.clone();
        let bar = h_flex()
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .pt_2()
            .when(self.full, |bar| {
                bar.pb_2().border_b_1().border_color(palette::hairline())
            })
            .child(
                Button::new("arch-diagram-close")
                    .icon(Icon::new(IconName::ArrowLeft))
                    .ghost()
                    .xsmall()
                    .tooltip("All diagrams")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.diagram = None;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text())
                    .child(title.clone()),
            )
            .child(
                Button::new("arch-diagram-ask")
                    .icon(Icon::new(IconName::MessageSquare))
                    .ghost()
                    .xsmall()
                    .tooltip("Ask for a change")
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(ArchEvent::Write {
                            thread: None,
                            text: format!("About the diagram “{title}”: "),
                        })
                    })),
            );
        let body = match self.open.as_ref().map(|open| &open.player) {
            Some(Ok(player)) => {
                let full = self.full;
                player.update(cx, |player, cx| {
                    player.set_loaded(loaded, cx);
                    player.set_wide(full, cx);
                });
                div()
                    .flex_1()
                    .min_h_0()
                    .child(player.clone())
                    .into_any_element()
            }
            Some(Err(wrong)) => empty(
                IconName::TriangleAlert,
                "This diagram doesn't work",
                wrong.join("\n"),
            )
            .into_any_element(),
            None => div().into_any_element(),
        };
        v_flex()
            .size_full()
            .child(bar)
            .child(body)
            .into_any_element()
    }

    fn render_decisions(&self, map: &ArchMap, cx: &mut Context<Self>) -> AnyElement {
        let superseded = map.superseded();
        let mut shown: Vec<(&str, &Decision)> = match &self.about {
            Some(id) => decisions_in(map, id),
            None => map.latest_decisions(),
        };
        // Those waiting for the human first, replaced ones last.
        let rank = |id: &str| match (
            superseded.contains(id),
            self.arch.read(cx).is_unreviewed(id),
        ) {
            (true, _) => 2,
            (false, true) => 0,
            (false, false) => 1,
        };
        shown.sort_by_key(|(id, _)| rank(id));
        let waiting = shown.iter().filter(|(id, _)| rank(id) == 0).count();
        let cards: Vec<AnyElement> = shown
            .iter()
            .enumerate()
            .flat_map(|(index, (id, decision))| {
                let heading = (index == waiting && waiting > 0).then(|| {
                    div()
                        .pt_2()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child("Earlier")
                        .into_any_element()
                });
                let card = self.render_decision(map, id, decision, superseded.contains(*id), cx);
                heading.into_iter().chain([card])
            })
            .collect();
        let about = self.about.as_ref().map(|id| {
            h_flex()
                .gap_1p5()
                .text_xs()
                .text_color(palette::subtle())
                .child("About")
                .child(div().text_color(palette::text()).child(name_of(map, id)))
                .child(
                    close_button("arch-about-clear", "Show every decision").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.about = None;
                            cx.notify();
                        },
                    )),
                )
        });
        if cards.is_empty() {
            return empty(
                IconName::ListChecks,
                "No decisions yet",
                "When an agent makes a choice you didn't ask for, it's listed here to look over.",
            )
            .into_any_element();
        }
        items::rail_scroll(
            "arch-decisions",
            self.list().children(about).children(cards),
        )
        .into_any_element()
    }

    /// A list of cards, no wider than is easy to read.
    fn list(&self) -> Div {
        v_flex().gap_2().when(self.full, |list| {
            list.w_full().max_w(px(LIST_WIDTH)).mx_auto()
        })
    }

    fn render_decision(
        &self,
        map: &ArchMap,
        id: &str,
        decision: &Decision,
        replaced: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let arch = self.arch.read(cx);
        let waiting = !replaced && arch.is_unreviewed(id);
        let thread = arch
            .decided_by(id)
            .filter(|thread| self.threads.contains(thread));
        let open = self.expanded.contains(id);
        let age = Duration::from_millis(now_ms().saturating_sub(decision.at).max(0) as u64);
        let mut note = vec![decision.agent.clone(), items::relative_time(age)];
        if decision.overruled {
            note.push("your choice".into());
        }
        if replaced {
            note.push("replaced".into());
        }
        note.retain(|part| !part.is_empty());
        let toggled = id.to_string();
        let key = |what: &str| SharedString::from(format!("arch-{what}-{id}"));

        let components: Vec<AnyElement> = decision
            .components
            .iter()
            .filter(|about| map.components.contains_key(*about))
            .map(|about| {
                let target = about.clone();
                div()
                    .id(SharedString::from(format!("arch-about-{id}-{about}")))
                    .px_1p5()
                    .rounded_sm()
                    .bg(palette::base())
                    .text_xs()
                    .text_color(palette::muted())
                    .cursor_pointer()
                    .hover(|style| style.text_color(palette::accent()))
                    .child(name_of(map, about))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(loaded) = this.loaded(cx) {
                            this.show_component(&loaded.map, &target, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        let mut buttons: Vec<AnyElement> = Vec::new();
        if waiting {
            let id = id.to_string();
            buttons.push(
                Button::new(key("ok"))
                    .label("Looks good")
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.arch.update(cx, |arch, cx| arch.review(&id, cx));
                    }))
                    .into_any_element(),
            );
        }
        if (waiting || open) && !replaced {
            let (id, title) = (id.to_string(), decision.title.clone());
            buttons.push(
                Button::new(key("push-back"))
                    .label("Push back")
                    .outline()
                    .xsmall()
                    .tooltip("Tell the agent what to change")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.arch.update(cx, |arch, cx| arch.review(&id, cx));
                        cx.emit(ArchEvent::Write {
                            thread,
                            text: format!("About your decision “{title}”: "),
                        });
                    }))
                    .into_any_element(),
            );
        }
        if let Some(thread) = thread.filter(|_| waiting || open) {
            buttons.push(
                Button::new(key("thread"))
                    .label("Open thread")
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(ArchEvent::OpenThread(thread));
                    }))
                    .into_any_element(),
            );
        }

        v_flex()
            .id(key("decision"))
            .gap_1p5()
            .p_2p5()
            .rounded_md()
            .border_1()
            .border_color(if waiting {
                palette::attention().opacity(0.35)
            } else {
                palette::hairline()
            })
            .bg(palette::panel_raised())
            .when(replaced, |card| card.opacity(0.6))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.expanded.remove(&toggled) {
                    this.expanded.insert(toggled.clone());
                }
                cx.notify();
            }))
            .child(
                h_flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text())
                            .child(decision.title.clone()),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.))
                        .flex_shrink_0()
                        .text_color(palette::subtle()),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(decision.choice.clone()),
            )
            .when(open, |card| {
                card.child(fact("Why", decision.why.clone())).children(
                    decision
                        .alternatives
                        .iter()
                        .map(|other| fact("Instead of", other.clone())),
                )
            })
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child(note.join(" · "))
                    .children(components),
            )
            .when(!buttons.is_empty(), |card| {
                card.child(h_flex().gap_1p5().pt_0p5().flex_wrap().children(buttons))
            })
            .into_any_element()
    }

    fn render_untracked(&self, elsewhere: Option<PathBuf>, cx: &mut Context<Self>) -> AnyElement {
        if let Some(elsewhere) = elsewhere {
            return empty(
                IconName::Network,
                "This worktree has no map",
                format!(
                    "It was made before the map was committed. Commit .helm/arch in {} and new \
                     swarms start with it.",
                    elsewhere.display()
                ),
            )
            .into_any_element();
        }
        if !self.own {
            return empty(
                IconName::Network,
                "No architecture map",
                "Start one from a thread in the project's own folder, then commit it so swarms \
                 have it too.",
            )
            .into_any_element();
        }
        empty(
            IconName::Network,
            "No architecture map yet",
            "An agent reads the code and maps its parts. From then on, agents keep the map and \
             their decisions up to date in .helm/arch, in your repository.",
        )
        .child(self.render_map_button(cx))
        .into_any_element()
    }

    fn render_map_button(&self, cx: &mut Context<Self>) -> AnyElement {
        if !AppState::global(cx).arch_tools() {
            return div()
                .text_xs()
                .text_color(palette::subtle())
                .child("Agents don't have the tools for it: they're off in Settings, under Tools.")
                .into_any_element();
        }
        Button::new("arch-start")
            .label("Map this repository")
            .icon(Icon::new(IconName::Sparkles))
            .primary()
            .small()
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ArchEvent::Map)))
            .into_any_element()
    }
}

impl Render for ArchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.arch.read(cx).state(&self.folder);
        let loaded = match state {
            ArchState::Tracked(loaded) => loaded,
            ArchState::Loading => return div().size_full().into_any_element(),
            ArchState::Untracked { elsewhere } => {
                let page = self.render_untracked(elsewhere, cx);
                // There has to be a way back.
                let back = self.full.then(|| {
                    h_flex()
                        .justify_end()
                        .px_2()
                        .py_1p5()
                        .child(self.render_full_button(cx))
                });
                return v_flex()
                    .size_full()
                    .children(back)
                    .child(div().flex_1().min_h_0().child(page))
                    .into_any_element();
            }
        };
        let map = &loaded.map;
        let body = match self.page {
            Page::Decisions => self.render_decisions(map, cx),
            Page::Diagrams => self.render_diagrams(&loaded, window, cx),
            Page::Map if map.components.is_empty() => empty(
                IconName::Network,
                "Nothing on the map yet",
                "It fills in as an agent records what it finds.",
            )
            .when(self.own && !loaded.newer, |page| {
                page.child(self.render_map_button(cx))
            })
            .into_any_element(),
            Page::Map if self.full => {
                let area = self.render_map(&loaded, cx);
                div()
                    .flex()
                    .size_full()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .children(self.render_breadcrumb(map, cx))
                            .child(area),
                    )
                    .child(self.render_beside(map, cx))
                    .into_any_element()
            }
            Page::Map => {
                let area = self.render_map(&loaded, cx);
                v_flex()
                    .size_full()
                    .children(self.render_breadcrumb(map, cx))
                    .child(area)
                    .children(self.render_below(map, cx))
                    .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .child(self.render_header(&loaded, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
struct NodeLook {
    selected: bool,
    dimmed: bool,
    outside: bool,
    gone: bool,
}

/// The decisions about a component or anything inside it that still stand,
/// newest first.
fn decisions_in<'a>(map: &'a ArchMap, id: &str) -> Vec<(&'a str, &'a Decision)> {
    let superseded = map.superseded();
    map.latest_decisions()
        .into_iter()
        .filter(|(key, decision)| {
            !superseded.contains(key)
                && decision
                    .components
                    .iter()
                    .any(|about| map.lineage(about).contains(&id))
        })
        .collect()
}

/// What there is to do in a diagram: "2 controls · 5 steps".
fn what_it_has(diagram: &Diagram) -> String {
    let count = |count: usize, what: &str| {
        let plural = if count == 1 { "" } else { "s" };
        (count > 0).then(|| format!("{count} {what}{plural}"))
    };
    let states = if diagram.start.is_some() {
        diagram.nodes.len()
    } else {
        0
    };
    let charts = diagram.values.iter().filter(|value| value.over.is_some());
    [
        count(diagram.controls.len(), "control"),
        count(diagram.steps.len(), "step"),
        count(states, "state"),
        count(charts.count(), "chart"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn name_of(map: &ArchMap, id: &str) -> SharedString {
    map.components
        .get(id)
        .map(|component| component.name.clone())
        .unwrap_or_else(|| id.to_string())
        .into()
}

/// The numbers of the steps that go along an arrow, on its middle.
fn step_badge(
    steps: &[usize],
    current: usize,
    points: &[arch::Point],
    camera: Camera,
) -> AnyElement {
    let curves: Vec<Curve> = arch::curves(points).collect();
    let (x, y) = curves
        .get(curves.len() / 2)
        .map(|curve| arch::along(*curve, 0.5))
        .unwrap_or_default();
    let text = steps
        .iter()
        .map(|step| (step + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let width = 12. + 6. * text.len() as f32;
    let now = steps.contains(&current);
    placed(
        arch::Rect {
            x: x - width / 2.,
            y: y - 9.,
            width,
            height: 18.,
        },
        camera,
    )
    .flex()
    .items_center()
    .justify_center()
    .rounded_full()
    .border_1()
    .border_color(if now {
        palette::accent()
    } else {
        palette::running().opacity(0.6)
    })
    .bg(if now {
        palette::accent()
    } else {
        palette::panel()
    })
    .text_size(px(10. * camera.zoom))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(if now {
        palette::base()
    } else {
        palette::running()
    })
    .child(text)
    .into_any_element()
}

fn count_badge(count: usize) -> Div {
    div()
        .px(px(5.))
        .rounded_full()
        .bg(palette::attention().opacity(0.18))
        .text_xs()
        .text_color(palette::attention())
        .font_weight(FontWeight::SEMIBOLD)
        .child(count.to_string())
}

fn close_button(id: &'static str, tip: &'static str) -> Button {
    Button::new(id)
        .icon(Icon::new(IconName::Close))
        .ghost()
        .xsmall()
        .tooltip(tip)
}

/// A short labelled line: "Why  Nobody reads older ones."
fn fact(label: &'static str, text: String) -> AnyElement {
    v_flex()
        .text_xs()
        .child(div().text_color(palette::subtle()).child(label))
        .child(div().text_color(palette::muted()).child(text))
        .into_any_element()
}

/// What a page says when there's nothing on it.
fn empty(name: IconName, title: &'static str, text: impl Into<SharedString>) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .text_center()
        .child(icon(name).text_color(palette::subtle()))
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text())
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette::subtle())
                .child(text.into()),
        )
}
