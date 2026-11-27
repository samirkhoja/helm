//! The iOS Simulator rail tab: pick a device, start it, watch its screen.
//! The screen is live (every frame, straight from the simulator, see
//! `helm_sim::LiveDevice`) on macOS; when that isn't available, it's a
//! screenshot taken a few times a second. Either way only while the tab shows.
//!
//! A Mac has one set of simulators, so Helm has one Simulator view, which
//! every folder's Simulator tab shows.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::f32::consts::SQRT_2;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_sim::{Device, Screen, ScreenShape};

use crate::terminal::{SendEscape, SendTab};
use crate::theme::palette;

/// The frame's bezel, at most, and its colour.
const BEZEL: f32 = 12.;
const BEZEL_COLOR: u32 = 0x0d0d0e;

/// How long the tab may go unseen before it stops taking pictures.
const UNSEEN: Duration = Duration::from_millis(1500);
/// How often the device list is read again.
const RELIST: Duration = Duration::from_secs(5);
/// How long the tab may go unseen before the live screen is let go.
#[cfg(target_os = "macos")]
const LIVE_UNSEEN: Duration = Duration::from_secs(5);

/// The app's one Simulator view, and whether this Mac has simulators.
struct Simulator {
    available: Option<bool>,
    view: Option<Entity<SimulatorView>>,
}

impl Global for Simulator {}

pub fn init(cx: &mut App) {
    cx.set_global(Simulator {
        available: None,
        view: None,
    });
    cx.spawn(async move |cx| {
        let available = cx
            .background_executor()
            .spawn(async { helm_sim::available() })
            .await;
        cx.update(|cx| {
            cx.global_mut::<Simulator>().available = Some(available);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Whether this Mac has Xcode's simulators (false until that's known).
pub fn available(cx: &App) -> bool {
    cx.global::<Simulator>().available == Some(true)
}

/// The Simulator view, made the first time it's shown.
pub fn view(cx: &mut App) -> Entity<SimulatorView> {
    if let Some(view) = &cx.global::<Simulator>().view {
        return view.clone();
    }
    let view = cx.new(SimulatorView::new);
    cx.global_mut::<Simulator>().view = Some(view.clone());
    view
}

/// The live screen of one device.
#[cfg(target_os = "macos")]
struct Live {
    udid: String,
    /// `None` while it opens.
    device: Option<helm_sim::LiveDevice>,
    frame: Option<helm_sim::Frame>,
    _frames: Option<Task<()>>,
}

pub struct SimulatorView {
    /// `None` until the first listing.
    devices: Option<Vec<Device>>,
    selected: Option<String>,
    frame: Option<Arc<RenderImage>>,
    /// Pictures replaced since the last paint; their GPU copies go then.
    retired: Vec<Arc<RenderImage>>,
    booting: bool,
    /// The device's screens, when it has more than one, and the one shown.
    displays: Vec<Screen>,
    display: Option<u32>,
    /// The screen was picked by hand, so Helm leaves it alone.
    display_chosen: bool,
    /// Screens tried in a row that came out black.
    dark: usize,
    error: Option<String>,
    shown_at: Instant,
    #[cfg(target_os = "macos")]
    live: Option<Live>,
    /// Devices whose live screen couldn't be opened, and why the last one
    /// couldn't; they get screenshots.
    live_failed: HashSet<String>,
    live_note: Option<String>,
    /// The keyboard goes to the device while this is focused.
    focus: FocusHandle,
    /// Where the screen was last drawn, for turning clicks into touches.
    screen_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// A finger is down (the mouse was pressed on the screen).
    touching: bool,
    /// Each device type's screen outlines, once read (for the frame).
    shapes: HashMap<String, Vec<(u32, ScreenShape)>>,
    /// Wakes the capture loop when the tab comes back into view.
    shown_again: async_channel::Sender<()>,
    _capture: Task<()>,
}

impl SimulatorView {
    fn new(cx: &mut Context<Self>) -> Self {
        let (shown_again, woken) = async_channel::bounded(1);
        Self {
            devices: None,
            selected: None,
            frame: None,
            retired: Vec::new(),
            booting: false,
            displays: Vec::new(),
            display: None,
            display_chosen: false,
            dark: 0,
            error: None,
            shown_at: Instant::now(),
            #[cfg(target_os = "macos")]
            live: None,
            live_failed: HashSet::new(),
            live_note: None,
            focus: cx.focus_handle(),
            screen_bounds: Rc::new(Cell::new(None)),
            touching: false,
            shapes: HashMap::new(),
            shown_again,
            _capture: cx.spawn(async move |this, cx| capture(this, woken, cx).await),
        }
    }

    fn selected_device(&self) -> Option<&Device> {
        let udid = self.selected.as_deref()?;
        self.devices
            .as_ref()?
            .iter()
            .find(|device| device.udid == udid)
    }

    /// Whether the chosen device's live screen is open.
    fn live_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.live.as_ref().is_some_and(|live| {
                live.device.is_some() && Some(&live.udid) == self.selected.as_ref()
            })
        }
        #[cfg(not(target_os = "macos"))]
        false
    }

    fn stop_live(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.live = None;
        }
    }

    /// The device whose live screen should open now, if any; marks it opening.
    #[cfg(target_os = "macos")]
    fn live_request(&mut self) -> Option<String> {
        if self.live.is_some() || self.shown_at.elapsed() >= UNSEEN {
            return None;
        }
        let udid = self
            .selected_device()
            .filter(|device| device.is_booted())
            .map(|device| device.udid.clone())
            .filter(|udid| !self.live_failed.contains(udid))?;
        self.live = Some(Live {
            udid: udid.clone(),
            device: None,
            frame: None,
            _frames: None,
        });
        Some(udid)
    }

    /// Whether a live screen is open (or opening).
    fn live_open(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.live.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Lets the live screen go once the tab has been out of view a while.
    #[cfg(target_os = "macos")]
    fn pause_live_if_unseen(&mut self) {
        if self.shown_at.elapsed() >= LIVE_UNSEEN
            && self.live.as_ref().is_some_and(|live| live.device.is_some())
        {
            self.live = None;
        }
    }

    #[cfg(target_os = "macos")]
    fn live_opened(
        &mut self,
        udid: String,
        opened: Result<helm_sim::LiveDevice, String>,
        slot: Arc<std::sync::Mutex<Option<helm_sim::Frame>>>,
        wake: async_channel::Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        // The device was changed while it opened.
        if self.live.as_ref().is_none_or(|live| live.udid != udid) {
            return;
        }
        match opened {
            Ok(device) => {
                let frames = cx.spawn(async move |this, cx| {
                    while wake.recv().await.is_ok() {
                        let frame = slot.lock().ok().and_then(|mut slot| slot.take());
                        if let Some(frame) = frame
                            && this
                                .update(cx, |view, cx| {
                                    if let Some(live) = &mut view.live {
                                        live.frame = Some(frame);
                                    }
                                    cx.notify();
                                })
                                .is_err()
                        {
                            break;
                        }
                    }
                });
                self.live = Some(Live {
                    udid,
                    device: Some(device),
                    frame: None,
                    _frames: Some(frames),
                });
                self.live_note = None;
            }
            Err(error) => {
                tracing::info!(%error, "no live simulator screen; using screenshots");
                self.live = None;
                self.live_failed.insert(udid);
                self.live_note = Some(error);
            }
        }
        cx.notify();
    }

    /// The device (and screen) to take a picture of now, if any.
    fn capture_target(&self) -> Option<(String, Option<u32>)> {
        if self.live_active() {
            return None;
        }
        (self.shown_at.elapsed() < UNSEEN)
            .then(|| self.selected_device())
            .flatten()
            .filter(|device| device.is_booted())
            .map(|device| (device.udid.clone(), self.display))
    }

    fn set_devices(&mut self, devices: Result<Vec<Device>, String>, cx: &mut Context<Self>) {
        match devices {
            Ok(devices) => {
                let known = self
                    .selected
                    .as_ref()
                    .is_some_and(|udid| devices.iter().any(|device| &device.udid == udid));
                if !known {
                    self.selected =
                        helm_sim::default_device(&devices).map(|device| device.udid.clone());
                }
                // A device that was shut down gets another try at a live
                // screen when it next starts.
                self.live_failed.retain(|udid| {
                    devices
                        .iter()
                        .any(|device| &device.udid == udid && device.is_booted())
                });
                if self.devices.as_ref() == Some(&devices) {
                    return;
                }
                self.devices = Some(devices);
                self.load_shapes(cx);
                // A device that stopped takes its live screen with it.
                if self
                    .selected_device()
                    .is_none_or(|device| !device.is_booted())
                {
                    self.stop_live();
                }
            }
            Err(error) => {
                self.devices.get_or_insert_with(Vec::new);
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    fn set_frame(&mut self, shot: Result<(RenderImage, bool), String>, cx: &mut Context<Self>) {
        match shot {
            Ok((image, dark)) => {
                if let Some(old) = self.frame.replace(Arc::new(image)) {
                    self.retired.push(old);
                }
                self.error = None;
                // On a device with several screens only one is lit (a foldable
                // shows one at a time); a black picture means look at the next.
                if dark && !self.display_chosen && self.dark + 1 < self.displays.len() {
                    self.dark += 1;
                    let at = self
                        .displays
                        .iter()
                        .position(|display| Some(display.id) == self.display)
                        .unwrap_or(0);
                    self.display = Some(self.displays[(at + 1) % self.displays.len()].id);
                } else if !dark {
                    self.dark = 0;
                }
            }
            Err(error) => {
                // A device with several screens: show the first, and offer the others.
                let displays = helm_sim::displays_in(&error);
                if let Some(first) = displays.first() {
                    self.display.get_or_insert(first.id);
                    self.displays = displays;
                    self.error = None;
                } else {
                    self.error = Some(error);
                }
            }
        }
        cx.notify();
    }

    /// The live device, when it takes input.
    #[cfg(target_os = "macos")]
    fn input(&self) -> Option<&helm_sim::LiveDevice> {
        self.live
            .as_ref()
            .filter(|live| Some(&live.udid) == self.selected.as_ref())
            .and_then(|live| live.device.as_ref())
            .filter(|device| device.has_input())
    }

    #[cfg(not(target_os = "macos"))]
    fn input(&self) -> Option<&()> {
        None
    }

    /// Where `position` falls on the device's screen, as fractions of its
    /// width and height (outside it: `None`, or the nearest edge if `clamp`).
    #[cfg(target_os = "macos")]
    fn screen_point(&self, position: Point<Pixels>, clamp: bool) -> Option<(f64, f64)> {
        let bounds = self.screen_bounds.get()?;
        let (width, height) = self
            .live
            .as_ref()
            .and_then(|live| live.frame.as_ref())
            .map(|frame| frame.size())?;
        if width == 0 || height == 0 {
            return None;
        }
        // The picture is fitted (contained) and centred in its box.
        let (box_width, box_height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let scale = (box_width / width as f32).min(box_height / height as f32);
        let (shown_width, shown_height) = (width as f32 * scale, height as f32 * scale);
        let left = f32::from(bounds.origin.x) + (box_width - shown_width) / 2.;
        let top = f32::from(bounds.origin.y) + (box_height - shown_height) / 2.;
        let x = (f32::from(position.x) - left) / shown_width;
        let y = (f32::from(position.y) - top) / shown_height;
        if clamp {
            Some((x.clamp(0., 1.) as f64, y.clamp(0., 1.) as f64))
        } else {
            ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x as f64, y as f64))
        }
    }

    #[cfg(target_os = "macos")]
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if let Some((x, y)) = self.screen_point(event.position, false)
            && let Some(device) = self.input()
        {
            device.touch(x, y, true);
            self.touching = true;
            cx.stop_propagation();
        }
    }

    #[cfg(target_os = "macos")]
    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if self.touching
            && event.pressed_button == Some(MouseButton::Left)
            && let Some((x, y)) = self.screen_point(event.position, true)
            && let Some(device) = self.input()
        {
            device.touch(x, y, true);
        }
    }

    #[cfg(target_os = "macos")]
    fn mouse_up(&mut self, position: Point<Pixels>) {
        if std::mem::take(&mut self.touching)
            && let Some((x, y)) = self.screen_point(position, true)
            && let Some(device) = self.input()
        {
            device.touch(x, y, false);
        }
    }

    /// A key typed while the screen has the keyboard.
    #[cfg(target_os = "macos")]
    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(device) = self.input() else {
            return;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform {
            // ⌘V types what's on the clipboard; other ⌘ keys stay Helm's.
            if keystroke.key == "v" {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    device.type_text(&text);
                }
                cx.stop_propagation();
            }
            return;
        }
        if keystroke.modifiers.control {
            return;
        }
        use helm_sim::keys;
        let special = match keystroke.key.as_str() {
            "enter" => Some(keys::RETURN),
            "backspace" => Some(keys::BACKSPACE),
            "delete" => Some(keys::DELETE),
            "left" => Some(keys::LEFT),
            "right" => Some(keys::RIGHT),
            "up" => Some(keys::UP),
            "down" => Some(keys::DOWN),
            "home" => Some(keys::HOME),
            "end" => Some(keys::END),
            "pageup" => Some(keys::PAGE_UP),
            "pagedown" => Some(keys::PAGE_DOWN),
            _ => None,
        };
        if let Some(usage) = special {
            device.key(usage, true);
            device.key(usage, false);
            cx.stop_propagation();
            return;
        }
        let text = keystroke
            .key_char
            .clone()
            .or_else(|| (keystroke.key == "space").then(|| " ".to_string()));
        if let Some(text) = text {
            device.type_text(&text);
            cx.stop_propagation();
        }
    }

    #[cfg(target_os = "macos")]
    fn send_key(&self, usage: u32) {
        if let Some(device) = self.input() {
            device.key(usage, true);
            device.key(usage, false);
        }
    }

    /// The device's screens and which one shows: the live screen's when it's
    /// open, else simctl's.
    fn screens(&self) -> (Vec<Screen>, Option<usize>) {
        #[cfg(target_os = "macos")]
        if self.live_active()
            && let Some(device) = self.live.as_ref().and_then(|live| live.device.as_ref())
        {
            return (device.screens().to_vec(), Some(device.current_screen()));
        }
        let current = self
            .displays
            .iter()
            .position(|display| Some(display.id) == self.display);
        (self.displays.clone(), current)
    }

    fn choose_screen(&mut self, index: usize, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.live_active()
            && let Some(device) = self.live.as_ref().and_then(|live| live.device.as_ref())
        {
            device.choose_screen(index);
            cx.notify();
            return;
        }
        if let Some(id) = self.displays.get(index).map(|display| display.id) {
            self.select_display(id, cx);
        }
    }

    fn select_display(&mut self, id: u32, cx: &mut Context<Self>) {
        self.display_chosen = true;
        if self.display != Some(id) {
            self.display = Some(id);
            if let Some(old) = self.frame.take() {
                self.retired.push(old);
            }
            cx.notify();
        }
    }

    /// Reads the chosen device's screen outlines from Xcode, once per type.
    fn load_shapes(&mut self, cx: &mut Context<Self>) {
        let Some(device_type) = self
            .selected_device()
            .map(|device| device.device_type.clone())
            .filter(|device_type| !self.shapes.contains_key(device_type))
        else {
            return;
        };
        // Marks it as being read, so it's read once.
        self.shapes.insert(device_type.clone(), Vec::new());
        cx.spawn(async move |this, cx| {
            let shapes = cx
                .background_executor()
                .spawn({
                    let device_type = device_type.clone();
                    async move { helm_sim::screen_shapes(&device_type) }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.shapes.insert(device_type, shapes);
                cx.notify();
            });
        })
        .detach();
    }

    /// The shown screen's corner radii, in the picture's pixels and turned
    /// as the picture is: the frame follows them.
    fn outline(&self) -> [f32; 4] {
        let shapes = self
            .selected_device()
            .and_then(|device| self.shapes.get(&device.device_type));
        let (screen, turns) = self.shown_screen();
        shapes
            .and_then(|shapes| {
                shapes
                    .iter()
                    .find(|(id, _)| Some(*id) == screen)
                    .or_else(|| shapes.first())
            })
            .map(|(_, shape)| shape.turned(turns))
            .unwrap_or_default()
    }

    /// The shown screen's number, if known, and the quarter turns its
    /// picture was turned to stand upright.
    fn shown_screen(&self) -> (Option<u32>, u8) {
        #[cfg(target_os = "macos")]
        if self.live_active()
            && let Some(device) = self.live.as_ref().and_then(|live| live.device.as_ref())
        {
            let screen = device.screens().get(device.current_screen());
            return (screen.map(|screen| screen.id), device.current_turns());
        }
        // simctl's pictures come upright.
        (self.display, 0)
    }

    pub fn select(&mut self, udid: String, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&udid) {
            self.stop_live();
            self.selected = Some(udid);
            if let Some(old) = self.frame.take() {
                self.retired.push(old);
            }
            self.displays.clear();
            self.display = None;
            self.display_chosen = false;
            self.dark = 0;
            self.error = None;
            self.load_shapes(cx);
            cx.notify();
        }
    }

    fn boot(&mut self, cx: &mut Context<Self>) {
        let Some(udid) = self.selected.clone() else {
            return;
        };
        self.booting = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let booted = cx
                .background_executor()
                .spawn(async move { helm_sim::boot(&udid).and_then(|_| helm_sim::devices()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.booting = false;
                view.set_devices(booted, cx);
            });
        })
        .detach();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let (screens, current_screen) = self.screens();
        let device = self.selected_device().cloned();
        let has_devices = self
            .devices
            .as_ref()
            .is_some_and(|devices| !devices.is_empty());
        let this = cx.entity().downgrade();
        let label = device
            .as_ref()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "Choose a device".into());
        h_flex()
            .h(px(40.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(palette::hairline())
            .child(
                Button::new("sim-device")
                    .label(label)
                    .ghost()
                    .small()
                    .dropdown_caret(true)
                    .disabled(!has_devices)
                    .dropdown_menu_with_anchor(Anchor::TopLeft, {
                        let this = this.clone();
                        // Built when it opens, from the list as it is then.
                        move |mut menu, _, cx| {
                            let Some(view) = this.upgrade() else {
                                return menu;
                            };
                            let view = view.read(cx);
                            let mut runtime: Option<&str> = None;
                            for device in view.devices.iter().flatten() {
                                if runtime != Some(device.runtime.as_str()) {
                                    menu = menu.label(device.runtime.clone());
                                    runtime = Some(device.runtime.as_str());
                                }
                                let this = this.clone();
                                let udid = device.udid.clone();
                                let name = if device.is_booted() {
                                    format!("{}  ·  on", device.name)
                                } else {
                                    device.name.clone()
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(name)
                                        .checked(view.selected.as_ref() == Some(&device.udid))
                                        .on_click(move |_, _, cx| {
                                            let udid = udid.clone();
                                            let _ =
                                                this.update(cx, |view, cx| view.select(udid, cx));
                                        }),
                                );
                            }
                            menu.max_h(px(420.)).scrollable(true)
                        }
                    }),
            )
            .when_some(device.as_ref(), |row, device| {
                row.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(palette::subtle())
                        .child(device.runtime.clone()),
                )
            })
            .child(div().flex_1())
            .when(screens.len() > 1, |row| {
                let shown = current_screen
                    .map(|index| screen_name(&screens, index))
                    .unwrap_or_else(|| "Screen".into());
                row.child(
                    Button::new("sim-display")
                        .label(shown)
                        .ghost()
                        .xsmall()
                        .dropdown_caret(true)
                        .tooltip("Which screen to show. Helm follows the lit one until you pick.")
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                            for index in 0..screens.len() {
                                let this = this.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(screen_name(&screens, index))
                                        .checked(current_screen == Some(index))
                                        .on_click(move |_, _, cx| {
                                            let _ = this.update(cx, |view, cx| {
                                                view.choose_screen(index, cx)
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
            })
            .when(self.input().is_some(), |row| {
                #[cfg(target_os = "macos")]
                let press = |button: helm_sim::Button| {
                    cx.listener(move |view: &mut Self, _: &ClickEvent, _, _| {
                        if let Some(device) = view.input() {
                            device.press(button);
                        }
                    })
                };
                #[cfg(target_os = "macos")]
                let row = row
                    .child(
                        Button::new("sim-home")
                            .icon(Icon::new(IconName::House))
                            .ghost()
                            .small()
                            .tooltip("Home")
                            .on_click(press(helm_sim::Button::Home)),
                    )
                    .child(
                        Button::new("sim-lock")
                            .icon(Icon::new(IconName::Lock))
                            .ghost()
                            .small()
                            .tooltip("Lock")
                            .on_click(press(helm_sim::Button::Lock)),
                    );
                row
            })
            .when_some(device.filter(|device| device.is_booted()), |row, device| {
                row.child(
                    Button::new("sim-open")
                        .icon(Icon::new(IconName::ExternalLink))
                        .ghost()
                        .small()
                        .tooltip("Open in Simulator")
                        .on_click(move |_, _, _| {
                            let _ = std::process::Command::new("/usr/bin/open")
                                .args(["-a", "Simulator", "--args", "-CurrentDeviceUDID"])
                                .arg(&device.udid)
                                .spawn();
                        }),
                )
            })
            .into_any_element()
    }

    fn render_body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let centered = || {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .text_center()
                .text_sm()
                .text_color(palette::subtle())
        };
        let waiting = |text: &'static str| {
            centered()
                .child(Spinner::new().with_size(px(18.)).color(palette::subtle()))
                .child(text)
                .into_any_element()
        };
        let Some(devices) = &self.devices else {
            return waiting("Looking for simulators…");
        };
        if devices.is_empty() {
            return centered()
                .child(icon_large(IconName::Smartphone))
                .child("No simulators. Add one in Xcode, under Window → Devices and Simulators.")
                .into_any_element();
        }
        let Some(device) = self.selected_device() else {
            return centered()
                .child("Choose a device above.")
                .into_any_element();
        };
        if !device.is_booted() {
            if self.booting || device.state == helm_sim::DeviceState::Booting {
                return waiting("Starting…");
            }
            return centered()
                .child(icon_large(IconName::Smartphone))
                .child(format!("{} isn't running.", device.name))
                .child(
                    Button::new("sim-boot")
                        .label("Start it")
                        .icon(Icon::new(IconName::Play))
                        .primary()
                        .small()
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.boot(cx))),
                )
                .into_any_element();
        }
        #[cfg(target_os = "macos")]
        if self.live_active()
            && let Some(frame) = self.live.as_ref().and_then(|live| live.frame.as_ref())
        {
            let bounds = self.screen_bounds.clone();
            let interactive = self.input().is_some();
            let focused = self.focus.is_focused(window);
            let device = self.live.as_ref().and_then(|live| live.device.as_ref());
            let problem = device.and_then(|device| device.input_problem());
            let reachable = device.is_some_and(|device| device.touches_shown_screen());
            let picture = frame.size();
            let picture = (picture.0 as f32, picture.1 as f32);
            let outline = self.outline();
            let hint: SharedString = if let Some(problem) = problem {
                format!("View only: {problem}.").into()
            } else if interactive && !reachable {
                "Helm can't tap this screen yet.".into()
            } else if !interactive {
                "View only.".into()
            } else if focused {
                "Typing goes to the simulator. Click elsewhere to stop.".into()
            } else {
                "Click to tap, drag to swipe, then type.".into()
            };
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("sim-screen")
                        .key_context("SimulatorScreen")
                        .track_focus(&self.focus)
                        .flex_1()
                        .min_h_0()
                        .p_4()
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                        .on_mouse_move(cx.listener(Self::mouse_move))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|view, event: &MouseUpEvent, _, _| {
                                view.mouse_up(event.position)
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|view, event: &MouseUpEvent, _, _| {
                                view.mouse_up(event.position)
                            }),
                        )
                        .on_key_down(
                            cx.listener(|view, event: &KeyDownEvent, _, cx| {
                                view.key_down(event, cx)
                            }),
                        )
                        .on_action(cx.listener(|view, _: &SendEscape, _, _| {
                            view.send_key(helm_sim::keys::ESCAPE)
                        }))
                        .on_action(
                            cx.listener(|view, _: &SendTab, _, _| {
                                view.send_key(helm_sim::keys::TAB)
                            }),
                        )
                        .child(framed(
                            surface(frame.0.clone())
                                .object_fit(ObjectFit::Contain)
                                .size_full()
                                .into_any_element(),
                            picture,
                            outline,
                            Some(bounds),
                        )),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .pb_3()
                        .text_center()
                        .text_xs()
                        .text_color(if focused {
                            palette::accent()
                        } else {
                            palette::subtle()
                        })
                        .child(hint),
                )
                .into_any_element();
        }
        let Some(frame) = self.frame.clone() else {
            // A lasting problem shows below; don't promise a picture.
            if self.error.is_some() {
                return centered()
                    .child(icon_large(IconName::Smartphone))
                    .child("Helm couldn't get this device's screen.")
                    .into_any_element();
            }
            return waiting("Getting the screen…");
        };
        let size = frame.size(0);
        let picture = (size.width.0 as f32, size.height.0 as f32);
        div()
            .flex_1()
            .min_h_0()
            .p_4()
            .child(framed(
                img(frame)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                picture,
                self.outline(),
                None,
            ))
            .into_any_element()
    }
}

/// A device's screen in a simple frame: a dark bezel hugging the picture
/// and following the screen's own outline (`corners`, its radii in the
/// picture's pixels), so a foldable's square hinge side shows. `picture` is
/// drawn fitted inside; `bounds` records where, for clicks.
fn framed(
    picture: AnyElement,
    size: (f32, f32),
    corners: [f32; 4],
    bounds: Option<Rc<Cell<Option<Bounds<Pixels>>>>>,
) -> Div {
    div().relative().size_full().child(picture).child(
        canvas(
            move |area, _, _| {
                if let Some(bounds) = &bounds {
                    bounds.set(Some(area));
                }
            },
            move |area, _, window, _| paint_bezel(area, size, corners, window),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

/// Draws the bezel around a `size` picture fitted (contained) in `area`.
fn paint_bezel(area: Bounds<Pixels>, size: (f32, f32), corners: [f32; 4], window: &mut Window) {
    let (width, height) = (f32::from(area.size.width), f32::from(area.size.height));
    if size.0 <= 0. || size.1 <= 0. || width <= 0. || height <= 0. {
        return;
    }
    let scale = (width / size.0).min(height / size.1);
    let shown = gpui_kit::size(px(size.0 * scale), px(size.1 * scale));
    let screen = Bounds::new(
        area.origin
            + point(
                (area.size.width - shown.width) / 2.,
                (area.size.height - shown.height) / 2.,
            ),
        shown,
    );
    let bezel = (f32::from(shown.width.min(shown.height)) * 0.035).clamp(5., BEZEL);
    // A ring's inside is rounded by its outside radius less its width, so a
    // ring `width` wide, rounded by the screen's radius plus that, rounds the
    // picture's corners off with the screen's own radius.
    let ring = |width: f32| {
        let around = |radius: f32| px(radius * scale + width);
        (
            screen.dilate(px(width)),
            Corners {
                top_left: around(corners[0]),
                top_right: around(corners[1]),
                bottom_right: around(corners[2]),
                bottom_left: around(corners[3]),
            },
        )
    };
    // Where a corner is very round, the picture's square corner reaches
    // past the bezel's outside: hide it under a wider ring in the tab's own
    // colour first.
    let largest = corners.iter().fold(0f32, |most, radius| most.max(*radius)) * scale;
    let cover_width = bezel.max(largest * (SQRT_2 - 1.)) + 2.;
    let (cover, cover_radii) = ring(cover_width);
    window.paint_quad(quad(
        cover,
        cover_radii,
        transparent_black(),
        px(cover_width),
        palette::base(),
        BorderStyle::Solid,
    ));
    let (device, radii) = ring(bezel);
    window.paint_quad(quad(
        device,
        radii,
        transparent_black(),
        px(bezel),
        crate::theme::hex(BEZEL_COLOR),
        BorderStyle::Solid,
    ));
    // A faint edge, so the device stands out from the dark rail.
    window.paint_quad(quad(
        device.dilate(px(1.)),
        Corners {
            top_left: radii.top_left + px(1.),
            top_right: radii.top_right + px(1.),
            bottom_right: radii.bottom_right + px(1.),
            bottom_left: radii.bottom_left + px(1.),
        },
        transparent_black(),
        px(1.),
        palette::hairline(),
        BorderStyle::Solid,
    ));
}

/// What to call screen `index`: a foldable's two by where they are (the
/// inner one is the bigger), any others by number.
fn screen_name(screens: &[Screen], index: usize) -> String {
    let area = |screen: &Screen| u64::from(screen.width) * u64::from(screen.height);
    match screens {
        [a, b] => {
            let (this, other) = if index == 0 { (a, b) } else { (b, a) };
            if area(this) > area(other) {
                "Inner screen".into()
            } else {
                "Outer screen".into()
            }
        }
        _ => format!("Screen {}", index + 1),
    }
}

fn icon_large(name: IconName) -> Icon {
    Icon::new(name).size(px(28.)).text_color(palette::subtle())
}

/// Takes pictures of the chosen device while the tab is in view, and keeps
/// the device list current.
async fn capture(
    this: WeakEntity<SimulatorView>,
    shown_again: async_channel::Receiver<()>,
    cx: &mut AsyncApp,
) {
    let mut listed: Option<Instant> = None;
    loop {
        let Ok((shown, live)) = this.read_with(cx, |view, _| {
            (view.shown_at.elapsed() < UNSEEN, view.live_open())
        }) else {
            return;
        };
        // Out of view, nothing is needed: once a live screen has been let
        // go, wait for the tab to show again.
        if !shown && !live {
            if shown_again.recv().await.is_err() {
                return;
            }
            continue;
        }
        if shown && listed.is_none_or(|at| at.elapsed() > RELIST) {
            let devices = cx
                .background_executor()
                .spawn(async { helm_sim::devices() })
                .await;
            listed = Some(Instant::now());
            if this
                .update(cx, |view, cx| view.set_devices(devices, cx))
                .is_err()
            {
                return;
            }
        }
        // The live screen when it can be had; screenshots otherwise.
        #[cfg(target_os = "macos")]
        {
            let Ok(request) = this.update(cx, |view, _| {
                view.pause_live_if_unseen();
                view.live_request()
            }) else {
                return;
            };
            if let Some(udid) = request {
                let slot = Arc::new(std::sync::Mutex::new(None::<helm_sim::Frame>));
                let (wake, woken) = async_channel::bounded::<()>(1);
                let opened = cx
                    .background_executor()
                    .spawn({
                        let (udid, slot) = (udid.clone(), slot.clone());
                        async move {
                            // Only the newest frame matters; the UI takes it when it can.
                            helm_sim::LiveDevice::open(&udid, move |frame| {
                                if let Ok(mut latest) = slot.lock() {
                                    *latest = Some(frame);
                                }
                                let _ = wake.try_send(());
                            })
                        }
                    })
                    .await;
                if this
                    .update(cx, |view, cx| {
                        view.live_opened(udid, opened, slot, woken, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
        let Ok(target) = this.read_with(cx, |view, _| view.capture_target()) else {
            return;
        };
        let Some((udid, display)) = target else {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            continue;
        };
        let shot = cx
            .background_executor()
            .spawn(
                async move { helm_sim::screenshot(&udid, display).and_then(|jpeg| decode(&jpeg)) },
            )
            .await;
        if this
            .update(cx, |view, cx| view.set_frame(shot, cx))
            .is_err()
        {
            return;
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
}

/// A screenshot as an image GPUI can draw, and whether it's all black (a
/// screen that's off).
fn decode(jpeg: &[u8]) -> Result<(RenderImage, bool), String> {
    let mut pixels = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .map_err(|error| format!("couldn't read the screenshot: {error}"))?
        .into_rgba8();
    // A sample is plenty: a lit screen has bright pixels all over.
    let dark = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .step_by(997)
        .all(|[r, g, b, _]| *r < 12 && *g < 12 && *b < 12);
    // GPUI draws BGRA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok((RenderImage::new(vec![image::Frame::new(pixels)]), dark))
}

impl Render for SimulatorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shown_at.elapsed() >= UNSEEN {
            let _ = self.shown_again.try_send(());
        }
        self.shown_at = Instant::now();
        for old in self.retired.drain(..) {
            let _ = window.drop_image(old);
        }
        let error = self.error.clone().or_else(|| {
            self.live_note
                .as_ref()
                .map(|note| format!("Showing screenshots: {note}."))
        });
        v_flex()
            .size_full()
            .bg(palette::base())
            .child(self.render_header(cx))
            .child(self.render_body(window, cx))
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .border_t_1()
                        .border_color(palette::hairline())
                        .text_xs()
                        .text_color(palette::attention())
                        .child(error),
                )
            })
    }
}
