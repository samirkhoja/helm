//! A device's screen as it changes, from Apple's simulator frameworks
//! (CoreSimulator and SimulatorKit, what Simulator.app itself uses). Each
//! change arrives as a frame ready for the GPU, at the device's own frame rate.
//!
//! These frameworks are private. Everything is looked up at run time and
//! checked before use, and the objects are remote proxies, so messages go
//! through `objc_msgSend` with explicit types. When something is missing,
//! [`LiveDevice::open`] fails and the caller falls back to screenshots.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::transmute;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::{ManualBlockEncoding, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::ffi::objc_msgSend;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Sel};
use objc2::sel;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreateWithIOSurface, CVPixelBufferPool, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSString, NSUUID};
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};

use crate::Screen;

/// A frame ready to draw: the screen as a GPU-backed YUV pixel buffer (the
/// format GPUI's surface element draws).
pub struct Frame(pub CFRetained<CVPixelBuffer>);

impl Frame {
    /// The picture's width and height in pixels.
    pub fn size(&self) -> (usize, usize) {
        (
            objc2_core_video::CVPixelBufferGetWidth(&self.0),
            objc2_core_video::CVPixelBufferGetHeight(&self.0),
        )
    }
}

// SAFETY: a CVPixelBuffer is a reference-counted CoreFoundation object usable
// from any thread; a frame only hands one from the capture queue to the UI.
unsafe impl Send for Frame {}

/// A hardware button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Home,
    Lock,
}

/// A subscription to a device's screens, and a way to touch and type on
/// it. Dropping it ends both.
pub struct LiveDevice {
    shared: Arc<Shared>,
    /// Sends touches, keys and button presses, or why it can't.
    input: Result<Input, String>,
    /// Each screen's descriptor and the id its callbacks are registered under.
    subscriptions: Vec<(Id, Retained<NSUUID>)>,
    /// What the descriptors hang off; kept alive with them.
    keep: Vec<Id>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: the objects are CoreSimulator proxies that may be messaged from any
// thread; a LiveDevice only unregisters from them, once, when dropped.
unsafe impl Send for LiveDevice {}

struct Shared {
    screens: Vec<Screen>,
    /// Each screen's latest framebuffer.
    surfaces: Mutex<Vec<Option<CFRetained<IOSurfaceRef>>>>,
    /// Whether each screen showed black last time (a screen that's off),
    /// and when it was last looked at.
    dark: Vec<AtomicBool>,
    sampled: Mutex<Vec<Option<Instant>>>,
    current: AtomicUsize,
    /// The screen was picked by hand: don't follow the lit one.
    chosen: AtomicBool,
    /// Quarter turns clockwise that stand each screen's picture upright (its
    /// interface turns while its panel stays put).
    turns: Vec<AtomicU8>,
    converter: Mutex<Converter>,
    on_frame: Box<dyn Fn(Frame) + Send + Sync>,
}

// SAFETY: the IOSurfaces are reference-counted CoreFoundation objects that
// may be used from any thread, and everything that changes is behind a mutex
// or an atomic. The capture queue and the UI thread both reach `Shared`.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

type Id = *mut AnyObject;

/// How often a screen's pixels are checked to see whether it's lit.
const SAMPLE_EVERY: Duration = Duration::from_millis(300);

const RTLD_NOW: c_int = 2;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Look in every loaded image.
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTPixelTransferSessionCreate(allocator: *const c_void, session: *mut *mut c_void) -> i32;
    fn VTPixelTransferSessionTransferImage(
        session: *mut c_void,
        source: &CVPixelBuffer,
        destination: &CVPixelBuffer,
    ) -> i32;
    fn VTPixelTransferSessionInvalidate(session: *mut c_void);
    fn VTSessionSetProperty(session: *mut c_void, key: *const c_void, value: *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

impl LiveDevice {
    /// Starts receiving `udid`'s screen. `on_frame` is called on a private
    /// queue with each new picture of the screen being shown.
    pub fn open(
        udid: &str,
        on_frame: impl Fn(Frame) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        autoreleasepool(|_| unsafe { Self::open_inner(udid, Box::new(on_frame)) })
    }

    unsafe fn open_inner(
        udid: &str,
        on_frame: Box<dyn Fn(Frame) + Send + Sync>,
    ) -> Result<Self, String> {
        let developer = developer_dir()?;
        load_frameworks(&developer)?;
        let class = AnyClass::get(c"SimServiceContext").ok_or("CoreSimulator changed")?;
        let screen_protocol = AnyProtocol::get(c"SimScreen").ok_or("SimulatorKit changed")?;

        let mut error: Id = ptr::null_mut();
        let developer = NSString::from_str(&developer);
        let context = msg!(
            class as *const AnyClass as Id,
            sel!(sharedServiceContextForDeveloperDir:error:),
            Retained::as_ptr(&developer) as Id => Id,
            &mut error as *mut Id => *mut Id;
            -> Id
        );
        let context = non_null(context, "couldn't reach CoreSimulator")?;
        let set = msg!(context, sel!(defaultDeviceSetWithError:), &mut error as *mut Id => *mut Id; -> Id);
        let set = non_null(set, "couldn't read the simulators")?;
        let devices = unsafe { get(set, sel!(devices)) }.ok_or("no simulators")?;
        let device = unsafe { array(devices) }
            .into_iter()
            .find(|device| unsafe {
                get(*device, sel!(UDID))
                    .and_then(|uuid| get(uuid, sel!(UUIDString)))
                    .and_then(|text| string(text))
                    .is_some_and(|id| id.eq_ignore_ascii_case(udid))
            })
            .ok_or("that simulator wasn't found")?;
        let io = unsafe { get(device, sel!(io)) }.ok_or("no access to the screen")?;
        let ports = unsafe { get(io, sel!(ioPorts)) }.ok_or("no access to the screen")?;

        let register = sel!(
            registerScreenCallbacksWithUUID:callbackQueue:frameCallback:surfacesChangedCallback:propertiesChangedCallback:
        );
        let mut found: Vec<(Id, Screen, u8)> = Vec::new();
        for port in unsafe { array(ports) } {
            let descriptor = unsafe {
                responds(port, sel!(descriptor))
                    .then(|| get(port, sel!(descriptor)))
                    .flatten()
            };
            let Some(descriptor) = descriptor else {
                continue;
            };
            let is_screen = msg!(
                descriptor,
                sel!(conformsToProtocol:),
                screen_protocol as *const AnyProtocol as *const c_void => *const c_void;
                -> Bool
            )
            .as_bool();
            if !is_screen || !unsafe { responds(descriptor, register) } {
                continue;
            }
            let Some(properties) = (unsafe { get(descriptor, sel!(screenProperties)) }) else {
                continue;
            };
            // Type 0 is a built-in screen; the others are external outputs
            // (TV out, wireless, a resizable window) with nothing on them.
            if msg!(properties, sel!(screenType); -> u64) != 0 {
                continue;
            }
            let name = unsafe { get(properties, sel!(name)).and_then(|text| string(text)) }
                .unwrap_or_else(|| "Screen".into());
            // Two doubles come back in registers on both Apple architectures.
            let Size { width, height } = msg!(properties, sel!(pixelSize); -> Size);
            let id = msg!(properties, sel!(screenID); -> u32);
            found.push((
                descriptor,
                Screen {
                    name,
                    width: width as u32,
                    height: height as u32,
                    id,
                },
                unsafe { upright_turns(properties) },
            ));
        }
        if found.is_empty() {
            return Err("this simulator has no screen to show".into());
        }

        let shared = Arc::new(Shared {
            screens: found.iter().map(|(_, screen, _)| screen.clone()).collect(),
            surfaces: Mutex::new(vec![None; found.len()]),
            dark: found.iter().map(|_| AtomicBool::new(false)).collect(),
            sampled: Mutex::new(vec![None; found.len()]),
            current: AtomicUsize::new(0),
            chosen: AtomicBool::new(false),
            turns: found
                .iter()
                .map(|(_, _, turns)| AtomicU8::new(*turns))
                .collect(),
            converter: Mutex::new(Converter::new()?),
            on_frame,
        });
        let queue = DispatchQueue::new("helm.simulator.screen", None);
        let queue_ptr = DispatchRetained::as_ptr(&queue).as_ptr() as *mut c_void;

        let mut subscriptions = Vec::new();
        for (index, (descriptor, _, _)) in found.iter().enumerate() {
            // The blocks cross to CoreSimulator's process, which needs each
            // one's type signature.
            let on_change = {
                let shared = shared.clone();
                RcBlock::with_encoding::<_, _, _, FrameBlock>(move || shared.changed(index))
            };
            let on_surfaces = {
                let shared = shared.clone();
                RcBlock::with_encoding::<_, _, _, SurfacesBlock>(
                    move |framebuffer: Id, _masked: Id| {
                        shared.set_surface(index, framebuffer);
                        shared.changed(index);
                    },
                )
            };
            // The interface turned (a foldable opened, a device rotated).
            let on_properties = {
                let shared = shared.clone();
                RcBlock::with_encoding::<_, _, _, PropertiesBlock>(move |properties: Id| {
                    let turns = unsafe { upright_turns(properties) };
                    if shared.turns[index].swap(turns, Ordering::Relaxed) != turns {
                        shared.changed(index);
                    }
                })
            };
            let uuid = NSUUID::new();
            // The callee copies the blocks.
            msg!(
                *descriptor,
                register,
                Retained::as_ptr(&uuid) as Id => Id,
                queue_ptr => *mut c_void,
                RcBlock::as_ptr(&on_change).cast() => *mut c_void,
                RcBlock::as_ptr(&on_surfaces).cast() => *mut c_void,
                RcBlock::as_ptr(&on_properties).cast() => *mut c_void;
                -> ()
            );
            unsafe { retain(*descriptor) };
            subscriptions.push((*descriptor, uuid));
        }
        let input = unsafe { Input::open(device) };
        let keep = [context, set, device, io]
            .into_iter()
            .map(|object| unsafe { retain(object) })
            .collect();
        Ok(Self {
            shared,
            input,
            subscriptions,
            keep,
            _queue: queue,
        })
    }

    /// The device's built-in screens (more than one on a foldable).
    pub fn screens(&self) -> &[Screen] {
        &self.shared.screens
    }

    /// The screen being shown.
    pub fn current_screen(&self) -> usize {
        self.shared.current.load(Ordering::Relaxed)
    }

    /// Quarter turns clockwise the shown screen's frames have been turned to
    /// stand upright.
    pub fn current_turns(&self) -> u8 {
        let index = self.current_screen().min(self.shared.turns.len() - 1);
        self.shared.turns[index].load(Ordering::Relaxed)
    }

    /// Whether touches, keys and buttons can be sent.
    pub fn has_input(&self) -> bool {
        self.input.is_ok()
    }

    /// Why input can't be sent, when it can't.
    pub fn input_problem(&self) -> Option<&str> {
        self.input.as_ref().err().map(String::as_str)
    }

    /// Whether touches reach the shown screen. Only the main screen (the
    /// lowest number) takes them: a foldable's inner screen doesn't yet.
    pub fn touches_shown_screen(&self) -> bool {
        let screens = &self.shared.screens;
        let current = &screens[self.current_screen().min(screens.len() - 1)];
        screens.iter().map(|screen| screen.id).min() == Some(current.id)
    }

    /// A finger on the shown screen at `(x, y)`, as fractions of its width
    /// and height as shown (upright): put down or moved (`down`), or lifted.
    pub fn touch(&self, x: f64, y: f64, down: bool) {
        let Ok(input) = &self.input else {
            return;
        };
        if !self.touches_shown_screen() {
            return;
        }
        // The digitizer is the panel's: turn the point back.
        let (x, y) = match self.current_turns() {
            1 => (y, 1. - x),
            2 => (1. - x, 1. - y),
            3 => (1. - y, x),
            _ => (x, y),
        };
        input.touch(x.clamp(0., 1.), y.clamp(0., 1.), down);
    }

    /// A key, by its USB HID keyboard usage (see [`crate::key_usage`]).
    pub fn key(&self, usage: u32, down: bool) {
        if let Ok(input) = &self.input {
            input.key(usage, down);
        }
    }

    /// Types `text` as key presses (with Shift where needed). Characters a
    /// keyboard can't type are skipped.
    pub fn type_text(&self, text: &str) {
        for ch in text.chars() {
            let Some((usage, shift)) = crate::key_usage(ch) else {
                continue;
            };
            if shift {
                self.key(LEFT_SHIFT, true);
            }
            self.key(usage, true);
            self.key(usage, false);
            if shift {
                self.key(LEFT_SHIFT, false);
            }
        }
    }

    /// Presses and releases a hardware button.
    pub fn press(&self, button: Button) {
        if let Ok(input) = &self.input {
            input.button(button, true);
            input.button(button, false);
        }
    }

    /// Shows `index` from now on, rather than following the lit screen.
    pub fn choose_screen(&self, index: usize) {
        if index < self.shared.screens.len() {
            self.shared.chosen.store(true, Ordering::Relaxed);
            self.shared.current.store(index, Ordering::Relaxed);
            self.shared.changed(index);
        }
    }
}

/// `void (^)(void)`
struct FrameBlock;
// SAFETY: matches the frame callback's declared type.
unsafe impl ManualBlockEncoding for FrameBlock {
    type Arguments = ();
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v8@?0";
}

/// `void (^)(IOSurface *framebuffer, IOSurface *masked)`
struct SurfacesBlock;
// SAFETY: matches the surfaces callback's declared type.
unsafe impl ManualBlockEncoding for SurfacesBlock {
    type Arguments = (Id, Id);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v24@?0@\"IOSurface\"8@\"IOSurface\"16";
}

/// `void (^)(id<SimScreenProperties>)`
struct PropertiesBlock;
// SAFETY: matches the properties callback's declared type.
unsafe impl ManualBlockEncoding for PropertiesBlock {
    type Arguments = (Id,);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v16@?0@\"<SimScreenProperties>\"8";
}

/// SimulatorKit's HID client for one device, and the functions that build
/// its messages.
struct Input {
    client: Id,
    touch: TouchFn,
    key: KeyFn,
    button: ButtonFn,
}

type TouchFn = unsafe extern "C" fn(*mut Point, *mut Point, u32, usize, Size, u32) -> *mut c_void;
type KeyFn = unsafe extern "C" fn(i32, i32) -> *mut c_void;
type ButtonFn = unsafe extern "C" fn(i32, i32, i32) -> *mut c_void;

/// The main screen's touch target.
const TOUCH_TARGET: u32 = 0x32;
/// Hardware buttons' target.
const BUTTON_TARGET: i32 = 0x33;
/// Event directions (as NSEvent types for touches).
const DOWN: i32 = 1;
const UP: i32 = 2;
/// The left Shift key's HID usage.
const LEFT_SHIFT: u32 = 0xE1;

impl Input {
    unsafe fn open(device: Id) -> Result<Self, String> {
        let symbol = |name: &CStr| {
            let pointer = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
            (!pointer.is_null()).then_some(pointer)
        };
        let (Some(touch), Some(key), Some(button)) = (
            symbol(c"IndigoHIDMessageForMouseNSEvent"),
            symbol(c"IndigoHIDMessageForKeyboardArbitrary"),
            symbol(c"IndigoHIDMessageForButton"),
        ) else {
            return Err("SimulatorKit has no input functions".into());
        };
        let class = AnyClass::get(c"SimulatorKit.SimDeviceLegacyHIDClient")
            .ok_or("SimulatorKit has no input client")?;
        let blank = unsafe { get(class as *const AnyClass as Id, sel!(alloc)) }
            .ok_or("couldn't make an input client")?;
        let mut error: Id = ptr::null_mut();
        let client = msg!(
            blank,
            sel!(initWithDevice:error:),
            device => Id,
            &mut error as *mut Id => *mut Id;
            -> Id
        );
        let client = non_null(client, "the input client didn't start")?;
        if !unsafe {
            responds(
                client,
                sel!(sendWithMessage:freeWhenDone:completionQueue:completion:),
            )
        } {
            unsafe { release(client) };
            return Err("the input client can't send".into());
        }
        Ok(Self {
            client,
            touch: unsafe { transmute::<*mut c_void, TouchFn>(touch) },
            key: unsafe { transmute::<*mut c_void, KeyFn>(key) },
            button: unsafe { transmute::<*mut c_void, ButtonFn>(button) },
        })
    }

    fn touch(&self, x: f64, y: f64, down: bool) {
        let mut point = Point { x, y };
        let kind = if down { DOWN } else { UP } as usize;
        // The size is a unit square: the point is already a fraction.
        let unit = Size {
            width: 1.,
            height: 1.,
        };
        let message =
            unsafe { (self.touch)(&mut point, ptr::null_mut(), TOUCH_TARGET, kind, unit, 0) };
        self.send(message);
    }

    fn key(&self, usage: u32, down: bool) {
        let message = unsafe { (self.key)(usage as i32, if down { DOWN } else { UP }) };
        self.send(message);
    }

    fn button(&self, button: Button, down: bool) {
        let source = match button {
            Button::Home => 0x0,
            Button::Lock => 0x1,
        };
        let message = unsafe { (self.button)(source, if down { DOWN } else { UP }, BUTTON_TARGET) };
        self.send(message);
    }

    /// Hands a message to the client, which frees it once sent. Messages go
    /// out in order.
    fn send(&self, message: *mut c_void) {
        if message.is_null() {
            return;
        }
        msg!(
            self.client,
            sel!(sendWithMessage:freeWhenDone:completionQueue:completion:),
            message => *mut c_void,
            Bool::YES => Bool,
            ptr::null_mut() => *mut c_void,
            ptr::null_mut() => *mut c_void;
            -> ()
        );
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe { release(self.client) };
    }
}

impl Drop for LiveDevice {
    fn drop(&mut self) {
        let unregister = sel!(unregisterScreenCallbacksWithUUID:);
        for (descriptor, uuid) in &self.subscriptions {
            unsafe {
                if responds(*descriptor, unregister) {
                    msg!(*descriptor, unregister, Retained::as_ptr(uuid) as Id => Id; -> ());
                }
                release(*descriptor);
            }
        }
        for object in &self.keep {
            unsafe { release(*object) };
        }
    }
}

impl Shared {
    fn set_surface(&self, index: usize, framebuffer: Id) {
        // The IOSurface object is the CoreFoundation IOSurfaceRef.
        let surface = NonNull::new(framebuffer.cast::<IOSurfaceRef>())
            .map(|surface| unsafe { CFRetained::retain(surface) });
        if let Ok(mut surfaces) = self.surfaces.lock()
            && let Some(slot) = surfaces.get_mut(index)
        {
            *slot = surface;
        }
    }

    /// Screen `index` drew something: follow it if it's the lit one, and
    /// hand on a frame if it's the one shown.
    /// Whether screen `index` is due another look at its pixels.
    fn sample_due(&self, index: usize) -> bool {
        let Ok(mut sampled) = self.sampled.lock() else {
            return false;
        };
        let due = sampled[index].is_none_or(|at| at.elapsed() >= SAMPLE_EVERY);
        if due {
            sampled[index] = Some(Instant::now());
        }
        due
    }

    fn changed(&self, index: usize) {
        let surface = self
            .surfaces
            .lock()
            .ok()
            .and_then(|surfaces| surfaces.get(index).cloned().flatten());
        let Some(surface) = surface else {
            return;
        };
        // Following the lit screen: only when Helm is choosing, only for the
        // shown screen or (once that has gone dark) the others, and only now
        // and then, as reading pixels isn't free.
        let current = self.current.load(Ordering::Relaxed);
        if self.screens.len() > 1
            && !self.chosen.load(Ordering::Relaxed)
            && (index == current || self.dark[current].load(Ordering::Relaxed))
            && self.sample_due(index)
        {
            let dark = is_dark(&surface);
            self.dark[index].store(dark, Ordering::Relaxed);
            if !dark && index != current && self.dark[current].load(Ordering::Relaxed) {
                self.current.store(index, Ordering::Relaxed);
            }
        }
        if self.current.load(Ordering::Relaxed) != index {
            return;
        }
        let turns = self.turns[index].load(Ordering::Relaxed);
        let frame = self
            .converter
            .lock()
            .ok()
            .and_then(|mut converter| converter.convert(&surface, turns));
        if let Some(frame) = frame {
            (self.on_frame)(Frame(frame));
        }
    }
}

/// Whether a screen is all black (off), from a sample of its pixels.
fn is_dark(surface: &IOSurfaceRef) -> bool {
    let options = IOSurfaceLockOptions::ReadOnly;
    if unsafe { surface.lock(options, ptr::null_mut()) } != 0 {
        return false;
    }
    let (width, height, stride) = (surface.width(), surface.height(), surface.bytes_per_row());
    let base = surface.base_address().as_ptr().cast::<u8>();
    let mut dark = true;
    'sample: for row in (0..height).step_by((height / 40).max(1)) {
        for column in (0..width).step_by((width / 40).max(1)) {
            // BGRA, four bytes a pixel.
            let pixel =
                unsafe { std::slice::from_raw_parts(base.add(row * stride + column * 4), 3) };
            if pixel.iter().any(|&channel| channel >= 12) {
                dark = false;
                break 'sample;
            }
        }
    }
    unsafe { surface.unlock(options, ptr::null_mut()) };
    dark
}

/// Turns the screen's BGRA framebuffer into the YUV buffers GPUI draws, on
/// the GPU (VideoToolbox), into buffers reused from pools, standing it
/// upright where the interface is turned.
struct Converter {
    session: *mut c_void,
    /// Pools of output buffers, by size (upright and as the panel is).
    pools: Vec<((usize, usize), CFRetained<CVPixelBufferPool>)>,
    /// Turns pictures; made the first time one needs turning.
    rotator: Option<Rotator>,
}

// SAFETY: the sessions are only used under the converter's mutex.
unsafe impl Send for Converter {}

impl Converter {
    fn new() -> Result<Self, String> {
        let mut session = ptr::null_mut();
        let status = unsafe { VTPixelTransferSessionCreate(ptr::null(), &mut session) };
        if status != 0 || session.is_null() {
            return Err(format!("couldn't start converting frames ({status})"));
        }
        Ok(Self {
            session,
            pools: Vec::new(),
            rotator: None,
        })
    }

    fn convert(&mut self, surface: &IOSurfaceRef, turns: u8) -> Option<CFRetained<CVPixelBuffer>> {
        let mut source: *mut CVPixelBuffer = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreateWithIOSurface(None, surface, None, NonNull::from(&mut source))
        };
        if status != 0 {
            return None;
        }
        let source = unsafe { CFRetained::from_raw(NonNull::new(source)?) };
        // YUV 4:2:0 wants even sides.
        let size = (surface.width() & !1, surface.height() & !1);
        let converted = self.buffer(size)?;
        let status =
            unsafe { VTPixelTransferSessionTransferImage(self.session, &source, &converted) };
        if status != 0 {
            return None;
        }
        if turns.is_multiple_of(4) {
            return Some(converted);
        }
        let upright = if turns.is_multiple_of(2) {
            size
        } else {
            (size.1, size.0)
        };
        let turned = self.buffer(upright)?;
        if self.rotator.is_none() {
            self.rotator = Rotator::new();
        }
        // Without a rotator (before macOS 13) the picture stays as it is.
        let turned_ok = self
            .rotator
            .as_mut()
            .is_some_and(|rotator| rotator.turn(&converted, &turned, turns));
        Some(if turned_ok { turned } else { converted })
    }

    /// A buffer of `size` from its pool, making the pool on first use.
    fn buffer(&mut self, size: (usize, usize)) -> Option<CFRetained<CVPixelBuffer>> {
        if !self.pools.iter().any(|(made_for, _)| *made_for == size) {
            // A screen's two orientations are plenty to keep.
            if self.pools.len() >= 2 {
                self.pools.remove(0);
            }
            self.pools.push((size, make_pool(size)?));
        }
        let (_, pool) = self.pools.iter().find(|(made_for, _)| *made_for == size)?;
        let mut buffer: *mut CVPixelBuffer = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut buffer))
        };
        if status != 0 {
            return None;
        }
        Some(unsafe { CFRetained::from_raw(NonNull::new(buffer)?) })
    }
}

/// A pool of GPU-backed YUV buffers of one size.
fn make_pool(size: (usize, usize)) -> Option<CFRetained<CVPixelBufferPool>> {
    let format = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange as i32);
    let width = CFNumber::new_i64(size.0 as i64);
    let height = CFNumber::new_i64(size.1 as i64);
    let no_options = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let yes: &CFBoolean = CFBoolean::new(true);
    let keys: [&CFString; 5] = unsafe {
        [
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferWidthKey,
            kCVPixelBufferHeightKey,
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
        ]
    };
    let values: [&CFType; 5] = [&format, &width, &height, &no_options, yes];
    let attributes = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    let mut pool: *mut CVPixelBufferPool = ptr::null_mut();
    let status = unsafe {
        CVPixelBufferPool::create(
            None,
            None,
            Some(attributes.as_opaque()),
            NonNull::from(&mut pool),
        )
    };
    if status != 0 {
        return None;
    }
    Some(unsafe { CFRetained::from_raw(NonNull::new(pool)?) })
}

impl Drop for Converter {
    fn drop(&mut self) {
        unsafe {
            VTPixelTransferSessionInvalidate(self.session);
            CFRelease(self.session);
        }
    }
}

type RotationCreateFn = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
type RotateFn = unsafe extern "C" fn(*mut c_void, &CVPixelBuffer, &CVPixelBuffer) -> i32;
type InvalidateFn = unsafe extern "C" fn(*mut c_void);

/// VideoToolbox's pixel rotation (macOS 13 and later, so looked up rather
/// than linked: Helm still starts on older systems).
struct Rotator {
    session: *mut c_void,
    rotate: RotateFn,
    invalidate: InvalidateFn,
    /// `kVTPixelRotationPropertyKey_Rotation`, and the values for one, two
    /// and three quarter turns clockwise.
    key: *const c_void,
    values: [*const c_void; 3],
    /// The turns the session is set to.
    set_to: u8,
}

impl Rotator {
    fn new() -> Option<Self> {
        let symbol = |name: &CStr| {
            let pointer = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
            (!pointer.is_null()).then_some(pointer)
        };
        // The constants are CFStringRef variables: read the pointer each holds.
        let constant = |name: &CStr| {
            symbol(name)
                .map(|variable| unsafe { *(variable as *const *const c_void) })
                .filter(|value| !value.is_null())
        };
        let create: RotationCreateFn =
            unsafe { transmute(symbol(c"VTPixelRotationSessionCreate")?) };
        let rotate: RotateFn = unsafe { transmute(symbol(c"VTPixelRotationSessionRotateImage")?) };
        let invalidate: InvalidateFn =
            unsafe { transmute(symbol(c"VTPixelRotationSessionInvalidate")?) };
        let key = constant(c"kVTPixelRotationPropertyKey_Rotation")?;
        let values = [
            constant(c"kVTRotation_CW90")?,
            constant(c"kVTRotation_180")?,
            constant(c"kVTRotation_CCW90")?,
        ];
        let mut session = ptr::null_mut();
        if unsafe { create(ptr::null(), &mut session) } != 0 || session.is_null() {
            return None;
        }
        Some(Self {
            session,
            rotate,
            invalidate,
            key,
            values,
            set_to: 0,
        })
    }

    /// Writes `source` turned `turns` quarter turns clockwise into
    /// `destination`; false if it couldn't.
    fn turn(&mut self, source: &CVPixelBuffer, destination: &CVPixelBuffer, turns: u8) -> bool {
        let turns = turns % 4;
        if turns == 0 {
            return false;
        }
        if self.set_to != turns {
            let value = self.values[turns as usize - 1];
            if unsafe { VTSessionSetProperty(self.session, self.key, value) } != 0 {
                return false;
            }
            self.set_to = turns;
        }
        unsafe { (self.rotate)(self.session, source, destination) == 0 }
    }
}

impl Drop for Rotator {
    fn drop(&mut self) {
        unsafe {
            (self.invalidate)(self.session);
            CFRelease(self.session);
        }
    }
}

/// How far a screen's interface is turned, as quarter turns clockwise that
/// stand its picture upright (`uiOrientation`, which older runtimes may not
/// report).
unsafe fn upright_turns(properties: Id) -> u8 {
    if !unsafe { responds(properties, sel!(uiOrientation)) } {
        return 0;
    }
    crate::upright_turns(msg!(properties, sel!(uiOrientation); -> i64))
}

/// Loads CoreSimulator and SimulatorKit, whose protocols the proxies need.
fn load_frameworks(developer: &str) -> Result<(), String> {
    let kit = format!(
        "{}/../SharedFrameworks/SimulatorKit.framework/SimulatorKit",
        developer.trim_end_matches('/')
    );
    for path in [
        "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator".to_string(),
        kit,
    ] {
        let path = std::ffi::CString::new(path).map_err(|error| error.to_string())?;
        if unsafe { dlopen(path.as_ptr(), RTLD_NOW) }.is_null() {
            return Err("Xcode's simulator frameworks couldn't be loaded".into());
        }
    }
    Ok(())
}

/// The selected Xcode's Developer folder.
fn developer_dir() -> Result<String, String> {
    let output = std::process::Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .output()
        .map_err(|error| error.to_string())?;
    let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() && !dir.is_empty() {
        Ok(dir)
    } else {
        Err("no Xcode is selected".into())
    }
}

/// Sends an Objective-C message, typed at the call site:
/// `msg!(object, sel!(name:), argument => Type, …; -> Return)`. Each message
/// needs `objc_msgSend` called through a pointer of the method's exact type;
/// objc2's own `msg_send!` can't be used, as these objects are proxies whose
/// classes don't list the methods.
macro_rules! msg {
    ($object:expr, $selector:expr $(, $argument:expr => $kind:ty)* ; -> $ret:ty) => {{
        // Some callers are already unsafe functions.
        #[allow(unused_unsafe)]
        let send: unsafe extern "C" fn(Id, Sel $(, $kind)*) -> $ret =
            unsafe { transmute(objc_msgSend as *const ()) };
        #[allow(unused_unsafe)]
        let result = unsafe { send($object, $selector $(, $argument)*) };
        result
    }};
}
use msg;

#[repr(C)]
struct Size {
    width: f64,
    height: f64,
}

#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

unsafe fn get(object: Id, selector: Sel) -> Option<Id> {
    let result = msg!(object, selector; -> Id);
    (!result.is_null()).then_some(result)
}

unsafe fn responds(object: Id, selector: Sel) -> bool {
    msg!(object, sel!(respondsToSelector:), selector => Sel; -> Bool).as_bool()
}

unsafe fn retain(object: Id) -> Id {
    unsafe { objc2::ffi::objc_retain(object) }
}

unsafe fn release(object: Id) {
    unsafe { objc2::ffi::objc_release(object) }
}

/// A result that must not be nil.
fn non_null(object: Id, problem: &str) -> Result<Id, String> {
    if object.is_null() {
        Err(problem.to_string())
    } else {
        Ok(object)
    }
}

/// An NSArray's items.
unsafe fn array(object: Id) -> Vec<Id> {
    let length = msg!(object, sel!(count); -> usize);
    (0..length)
        .map(|index| msg!(object, sel!(objectAtIndex:), index => usize; -> Id))
        .filter(|item| !item.is_null())
        .collect()
}

/// An NSString's text.
unsafe fn string(object: Id) -> Option<String> {
    let text = msg!(object, sel!(UTF8String); -> *const c_char);
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}
