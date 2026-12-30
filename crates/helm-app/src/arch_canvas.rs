//! The canvas the Arch tab's maps and diagrams are drawn on: boxes and arrows
//! you can move, zoom and select.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::arch::{self, ComponentKind, Layout, NODE_WIDTH};

use crate::theme::palette;

/// How wide what's beside a map or diagram is, when that fills the window.
pub const SIDE_WIDTH: f32 = 360.;

/// Room around the map when it's fitted.
const MARGIN: f32 = 14.;
const MIN_ZOOM: f32 = 0.35;
const MAX_ZOOM: f32 = 2.;
/// The largest a small map is made to fill its area, in the rail and with
/// room to spare.
const LARGEST_FIT: f32 = 1.;
const LARGEST_WIDE_FIT: f32 = 1.5;
/// An area this wide has room to spare.
const WIDE: f32 = 700.;
/// The smallest a map is shrunk to fit; past that it's scrolled.
const READABLE_ZOOM: f32 = 0.7;
/// Captions are left out when they'd be smaller than this.
pub const CAPTION_ZOOM: f32 = 0.6;
/// A level with more arrows than this captions only the selected box's.
pub const CAPTIONED_ARROWS: usize = 10;
/// How much of the map stays in view however far it's dragged.
const KEEP_IN_VIEW: f32 = 48.;

/// Where the map is on the screen: a point `p` on it shows at
/// `p * zoom + (x, y)` from the corner of its area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub zoom: f32,
    pub x: f32,
    pub y: f32,
}

impl Camera {
    /// All of a map in an area, or its top when it would get too small.
    fn fit(area: (f32, f32), map: (f32, f32)) -> Self {
        let room = (area.0 - 2. * MARGIN, area.1 - 2. * MARGIN);
        let largest = if area.0 < WIDE {
            LARGEST_FIT
        } else {
            LARGEST_WIDE_FIT
        };
        let across = (room.0 / map.0.max(1.)).min(largest);
        let down = room.1 / map.1.max(1.);
        let zoom = across
            .min(down.max(READABLE_ZOOM))
            .clamp(MIN_ZOOM, MAX_ZOOM);
        Self {
            zoom,
            x: (area.0 - map.0 * zoom) / 2.,
            y: ((area.1 - map.1 * zoom) / 2.).max(MARGIN),
        }
    }

    /// Zoomed by `factor` around a point of the area, which stays put.
    fn zoomed(self, at: (f32, f32), factor: f32) -> Self {
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let by = zoom / self.zoom;
        Self {
            zoom,
            x: at.0 - (at.0 - self.x) * by,
            y: at.1 - (at.1 - self.y) * by,
        }
    }

    /// Moved just enough to show all of a box.
    fn revealing(self, rect: arch::Rect, area: (f32, f32)) -> Self {
        let shift = |at: f32, start: f32, size: f32, room: f32| {
            let start = at + start * self.zoom;
            let end = start + size * self.zoom;
            // Its start matters more, when there isn't room for both.
            let up = (end + MARGIN - room).max(0.).min((start - MARGIN).max(0.));
            let down = (MARGIN - start).max(0.);
            at - up + down
        };
        Self {
            x: shift(self.x, rect.x, rect.width, area.0),
            y: shift(self.y, rect.y, rect.height, area.1),
            ..self
        }
    }

    /// Moved, as far as leaves some of the map in view.
    fn moved(self, by: (f32, f32), area: (f32, f32), map: (f32, f32)) -> Self {
        let keep = |at: f32, area: f32, map: f32| {
            let map = map * self.zoom;
            let keep = KEEP_IN_VIEW.min(map).min(area);
            at.clamp(keep - map, area - keep)
        };
        Self {
            x: keep(self.x + by.0, area.0, map.0),
            y: keep(self.y + by.1, area.1, map.1),
            ..self
        }
    }
}

/// How many boxes fit side by side.
fn columns(width: f32) -> usize {
    ((width - 2. * MARGIN + 20.) / (NODE_WIDTH + 20.)).clamp(2., 5.) as usize
}

struct Drag {
    from: Point<Pixels>,
    camera: Camera,
}

/// What's on a canvas, and how it's being looked at.
#[derive(Default)]
pub struct Stage {
    /// `None` keeps everything fitted.
    camera: Option<Camera>,
    /// The camera only holds a fitted picture still while something is
    /// selected, so boxes don't move under the mouse as a card opens.
    held: bool,
    /// Where it was last drawn.
    area: Bounds<Pixels>,
    /// How big the picture is.
    size: (f32, f32),
    /// The box to keep in view.
    focus: Option<arch::Rect>,
    drag: Option<Drag>,
    /// The mouse moved far enough since it went down to not be a click.
    dragged: bool,
}

impl Stage {
    pub fn camera(&self) -> Camera {
        self.camera
            .unwrap_or_else(|| Camera::fit(self.area_size(), self.size))
    }

    pub fn columns(&self) -> usize {
        columns(self.area_size().0)
    }

    /// Whether the press that just ended moved the picture.
    pub fn was_dragged(&self) -> bool {
        self.dragged
    }

    fn area_size(&self) -> (f32, f32) {
        (
            f32::from(self.area.size.width),
            f32::from(self.area.size.height),
        )
    }

    fn is_measured(&self) -> bool {
        self.area.size.width > px(0.)
    }

    /// Takes a new picture, with the box to keep in view.
    pub fn show(&mut self, layout: &Layout, focus: Option<arch::Rect>) {
        self.size = (layout.width, layout.height);
        self.focus = focus;
    }

    /// Fits everything again.
    pub fn fit(&mut self) {
        self.camera = None;
        self.held = false;
        self.focus = None;
    }

    /// Holds the picture still while `focus` is selected, moving it only as
    /// far as shows all of that.
    pub fn hold(&mut self, focus: Option<arch::Rect>) {
        if self.camera.is_none() {
            self.camera = Some(self.camera());
            self.held = true;
        }
        self.focus = focus;
        self.reveal();
    }

    /// Nothing is selected any more.
    pub fn release(&mut self) {
        self.focus = None;
        if std::mem::take(&mut self.held) {
            self.camera = None;
        }
    }

    /// Moves just enough to show all of the box to keep in view.
    pub fn reveal(&mut self) {
        let Some(rect) = self.focus else {
            return;
        };
        let camera = self.camera();
        let moved = camera.revealing(rect, self.area_size());
        if moved != camera {
            self.held |= self.camera.is_none();
            self.camera = Some(moved);
        }
    }

    /// The human moved it: it stays where they put it.
    fn move_to(&mut self, camera: Camera, by: (f32, f32)) {
        self.camera = Some(camera.moved(by, self.area_size(), self.size));
        self.held = false;
    }

    fn zoom_by(&mut self, at: Option<Point<Pixels>>, factor: f32) {
        let at = at.unwrap_or_else(|| self.area.center()) - self.area.origin;
        let camera = self
            .camera()
            .zoomed((f32::from(at.x), f32::from(at.y)), factor);
        self.move_to(camera, (0., 0.));
    }

    fn press(&mut self, at: Point<Pixels>) {
        self.dragged = false;
        self.drag = Some(Drag {
            from: at,
            camera: self.camera(),
        });
    }

    /// Follows the mouse; returns whether anything moved.
    fn follow(&mut self, event: &MouseMoveEvent) -> bool {
        let Some(drag) = &self.drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go somewhere the canvas couldn't see.
            self.drag = None;
            return false;
        }
        let by = event.position - drag.from;
        let by = (f32::from(by.x), f32::from(by.y));
        if !self.dragged && by.0.hypot(by.1) < 4. {
            return false;
        }
        let camera = drag.camera;
        self.dragged = true;
        self.move_to(camera, by);
        true
    }

    fn scroll(&mut self, event: &ScrollEvent) {
        let by = event.delta.pixel_delta(px(16.));
        let by = (f32::from(by.x), f32::from(by.y));
        if event.modifiers.platform {
            self.zoom_by(Some(event.position), (by.1 / 200.).exp());
        } else {
            self.move_to(self.camera(), by);
        }
    }
}

/// An arrow to draw.
pub struct Arrow {
    pub points: Vec<arch::Point>,
    pub color: Hsla,
    pub width: f32,
    /// It doesn't apply just now.
    pub dashed: bool,
}

/// The canvas itself: `arrows`, with `on_top` placed over them by the stage's
/// camera, and buttons to zoom. `of` finds the stage in its view.
pub fn stage<V: 'static>(
    id: &'static str,
    of: fn(&mut V) -> &mut Stage,
    stage: &Stage,
    mut arrows: Vec<Arrow>,
    on_top: Vec<AnyElement>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let (camera, known, measured) = (stage.camera(), stage.area, stage.is_measured());
    // Those that stand out go over the rest, where they share a way.
    arrows.sort_by(|a, b| a.width.total_cmp(&b.width));
    let view = cx.entity().downgrade();
    let drawn = canvas(
        move |area, _, cx| {
            // Everything is placed for the area there was; one of another
            // size places it again, once this is drawn.
            if area != known {
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| {
                        let stage = of(this);
                        stage.area = area;
                        stage.reveal();
                        cx.notify();
                    });
                });
            }
        },
        move |area, _, window, _| {
            if measured {
                for arrow in &arrows {
                    paint_arrow(area.origin, camera, arrow, window);
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    let zoom = |id: &'static str, name: IconName, tip: &'static str| {
        Button::new(id)
            .icon(Icon::new(name))
            .ghost()
            .xsmall()
            .tooltip(tip)
    };
    let controls = h_flex()
        .absolute()
        .bottom_1()
        .right_1()
        .gap_0p5()
        .rounded_md()
        .bg(palette::panel().opacity(0.9))
        // Clicks here aren't the canvas's.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            zoom("stage-zoom-out", IconName::Minus, "Zoom out").on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    of(this).zoom_by(None, 0.8);
                    cx.notify();
                },
            )),
        )
        .child(
            zoom("stage-fit", IconName::Maximize, "Fit it all")
                .disabled(stage.camera.is_none())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    of(this).fit();
                    cx.notify();
                })),
        )
        .child(
            zoom("stage-zoom-in", IconName::Plus, "Zoom in").on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    of(this).zoom_by(None, 1.25);
                    cx.notify();
                },
            )),
        );

    div()
        .id(id)
        .relative()
        .flex_1()
        .min_h(px(120.))
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, _| of(this).press(event.position)),
        )
        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
            if of(this).follow(event) {
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseUpEvent, _, _| of(this).drag = None),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseUpEvent, _, _| of(this).drag = None),
        )
        .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
            cx.stop_propagation();
            of(this).scroll(event);
            cx.notify();
        }))
        .on_pinch(cx.listener(move |this, event: &PinchEvent, _, cx| {
            cx.stop_propagation();
            of(this).zoom_by(Some(event.position), 1. + event.delta);
            cx.notify();
        }))
        .child(drawn)
        .when(measured, |area| area.children(on_top))
        .child(controls)
}

/// An element over a place on the map.
pub fn placed(rect: arch::Rect, camera: Camera) -> Div {
    div()
        .absolute()
        .left(px(rect.x * camera.zoom + camera.x))
        .top(px(rect.y * camera.zoom + camera.y))
        .w(px(rect.width * camera.zoom))
        .h(px(rect.height * camera.zoom))
}

/// Draws an arrow along its route, ending in a head.
fn paint_arrow(origin: Point<Pixels>, camera: Camera, arrow: &Arrow, window: &mut Window) {
    let Arrow {
        points,
        color,
        width,
        dashed,
    } = arrow;
    let on_screen = |(x, y): arch::Point| {
        origin
            + point(
                px(x * camera.zoom + camera.x),
                px(y * camera.zoom + camera.y),
            )
    };
    let [.., before, tip] = points.as_slice() else {
        return;
    };
    // Arrows arrive straight up or down.
    let way = if tip.1 > before.1 { 1. } else { -1. };
    let head = 6. * camera.zoom.max(0.6);
    let mut points = points.to_vec();
    if let Some(last) = points.last_mut() {
        last.1 -= way * head / camera.zoom * 0.8;
    }
    let mut line = PathBuilder::stroke(px(width * camera.zoom.clamp(0.7, 1.4)));
    if *dashed {
        line = line.dash_array(&[px(4.), px(4.)]);
    }
    line.move_to(on_screen(points[0]));
    for (_, a, b, end) in arch::curves(&points) {
        line.cubic_bezier_to(on_screen(end), on_screen(a), on_screen(b));
    }
    if let Ok(path) = line.build() {
        window.paint_path(path, *color);
    }
    let tip = on_screen(*tip);
    let base = tip.y - px(way * head);
    let mut arrowhead = PathBuilder::fill();
    arrowhead.move_to(tip);
    arrowhead.line_to(point(tip.x - px(head * 0.55), base));
    arrowhead.line_to(point(tip.x + px(head * 0.55), base));
    arrowhead.close();
    if let Ok(path) = arrowhead.build() {
        window.paint_path(path, *color);
    }
}

pub fn kind_icon(kind: ComponentKind) -> IconName {
    match kind {
        ComponentKind::App => IconName::AppWindow,
        ComponentKind::Service => IconName::Server,
        ComponentKind::Library => IconName::Package,
        ComponentKind::Module => IconName::Box,
        ComponentKind::Store => IconName::Database,
        ComponentKind::External => IconName::Globe,
    }
}

pub fn kind_color(kind: ComponentKind) -> Hsla {
    match kind {
        ComponentKind::App => palette::accent(),
        ComponentKind::Service => palette::running(),
        ComponentKind::Library => palette::review(),
        ComponentKind::Store => palette::success(),
        ComponentKind::Module | ComponentKind::External => palette::subtle(),
    }
}

pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max - 1).collect();
    format!("{}…", kept.trim_end())
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob import brings its own `test` macro.
    use super::{Camera, MARGIN, READABLE_ZOOM, clip, columns};
    use helm_core::arch::Rect;

    #[test]
    fn a_map_is_fitted_or_starts_at_its_top() {
        // Room to spare: full size, in the middle.
        let camera = Camera::fit((400., 400.), (300., 200.));
        assert_eq!((camera.zoom, camera.x, camera.y), (1., 50., 100.));
        // With the window to itself, a small one is made larger, up to a point.
        let camera = Camera::fit((1080., 800.), (300., 200.));
        assert_eq!((camera.zoom, camera.x, camera.y), (1.5, 315., 250.));
        let camera = Camera::fit((1080., 800.), (300., 600.));
        assert!(camera.zoom > 1.2 && 600. * camera.zoom <= 800. - 2. * MARGIN + 0.01);
        // A little too tall: all of it, smaller.
        let camera = Camera::fit((400., 400.), (300., 450.));
        assert!(camera.zoom < 1. && camera.zoom > READABLE_ZOOM);
        // Far too tall: readable, from the top.
        let camera = Camera::fit((400., 400.), (300., 4000.));
        assert_eq!((camera.zoom, camera.y), (READABLE_ZOOM, MARGIN));
        // Before the area is known, nothing breaks.
        assert!(Camera::fit((0., 0.), (0., 0.)).zoom > 0.);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_mouse() {
        let camera = Camera {
            zoom: 1.,
            x: 20.,
            y: -30.,
        };
        let at = (120., 90.);
        let on_map = |camera: Camera| {
            (
                (at.0 - camera.x) / camera.zoom,
                (at.1 - camera.y) / camera.zoom,
            )
        };
        let zoomed = camera.zoomed(at, 1.5);
        assert_eq!(zoomed.zoom, 1.5);
        assert_eq!(on_map(zoomed), on_map(camera));
        assert_eq!(camera.zoomed(at, 100.).zoom, super::MAX_ZOOM);
    }

    #[test]
    fn the_map_cannot_be_lost() {
        let camera = Camera::fit((300., 300.), (200., 200.));
        let far = camera.moved((9000., -9000.), (300., 300.), (200., 200.));
        assert!(far.x < 300. && far.y > -200., "{far:?}");
    }

    #[test]
    fn a_selected_box_is_brought_into_view() {
        let camera = Camera {
            zoom: 1.,
            x: 0.,
            y: 0.,
        };
        let at = |y: f32| Rect {
            x: 50.,
            y,
            width: 140.,
            height: 46.,
        };
        // In view already: nothing moves.
        assert_eq!(camera.revealing(at(100.), (300., 300.)), camera);
        // Below, then above.
        let moved = camera.revealing(at(400.), (300., 300.));
        assert_eq!(moved.y + 400. + 46., 300. - MARGIN);
        let moved = camera.revealing(at(-80.), (300., 300.));
        assert_eq!(moved.y - 80., MARGIN);
    }

    #[test]
    fn a_narrow_rail_still_gets_two_columns() {
        assert_eq!(columns(280.), 2);
        assert_eq!(columns(336.), 2);
        assert_eq!(columns(520.), 3);
        assert_eq!(columns(3000.), 5);
    }

    #[test]
    fn captions_are_clipped_by_character() {
        assert_eq!(clip("saves in", 22), "saves in");
        assert_eq!(clip("ééééé", 4), "ééé…");
    }
}
