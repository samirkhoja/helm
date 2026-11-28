//! Xcode for Helm. The iOS Simulator through Apple's `xcrun simctl`: the
//! devices Xcode has, booting one, and pictures of its screen; its live
//! screen and input (macOS only); and Xcode's tool server for agents
//! ([`xcode`]).
//!
//! Everything here blocks (each call runs `simctl`), so callers run it in the
//! background. Off macOS there is no simulator: [`available`] is false and
//! there are no devices.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

pub mod xcode;

#[cfg(target_os = "macos")]
mod live;
#[cfg(target_os = "macos")]
pub use live::{Button, Frame, LiveDevice};

/// Quarter turns clockwise that stand a screen's picture upright, from its
/// interface orientation (`UIInterfaceOrientation`): the panel stays put
/// while the interface turns, as on a foldable opened flat or a rotated iPad.
pub fn upright_turns(orientation: i64) -> u8 {
    match orientation {
        3 => 1,
        2 => 2,
        4 => 3,
        _ => 0,
    }
}

/// The USB HID keyboard usage that types `ch` on a US keyboard, and whether
/// it needs Shift. Simulator key events are HID usages.
pub fn key_usage(ch: char) -> Option<(u32, bool)> {
    const SHIFTED_DIGITS: &str = ")!@#$%^&*(";
    let plain = |usage: u32| Some((usage, false));
    let shifted = |usage: u32| Some((usage, true));
    match ch {
        'a'..='z' => plain(0x04 + (ch as u32 - 'a' as u32)),
        'A'..='Z' => shifted(0x04 + (ch as u32 - 'A' as u32)),
        '1'..='9' => plain(0x1E + (ch as u32 - '1' as u32)),
        '0' => plain(0x27),
        '\n' | '\r' => plain(0x28),
        '\t' => plain(0x2B),
        ' ' => plain(0x2C),
        '-' => plain(0x2D),
        '_' => shifted(0x2D),
        '=' => plain(0x2E),
        '+' => shifted(0x2E),
        '[' => plain(0x2F),
        '{' => shifted(0x2F),
        ']' => plain(0x30),
        '}' => shifted(0x30),
        '\\' => plain(0x31),
        '|' => shifted(0x31),
        ';' => plain(0x33),
        ':' => shifted(0x33),
        '\'' => plain(0x34),
        '"' => shifted(0x34),
        '`' => plain(0x35),
        '~' => shifted(0x35),
        ',' => plain(0x36),
        '<' => shifted(0x36),
        '.' => plain(0x37),
        '>' => shifted(0x37),
        '/' => plain(0x38),
        '?' => shifted(0x38),
        _ => SHIFTED_DIGITS.find(ch).map(|digit| {
            // ")" is Shift-0, "!" Shift-1, …
            let usage = if digit == 0 {
                0x27
            } else {
                0x1E + digit as u32 - 1
            };
            (usage, true)
        }),
    }
}

/// HID usages for keys that aren't characters.
pub mod keys {
    pub const RETURN: u32 = 0x28;
    pub const ESCAPE: u32 = 0x29;
    pub const BACKSPACE: u32 = 0x2A;
    pub const TAB: u32 = 0x2B;
    pub const SPACE: u32 = 0x2C;
    pub const HOME: u32 = 0x4A;
    pub const PAGE_UP: u32 = 0x4B;
    pub const DELETE: u32 = 0x4C;
    pub const END: u32 = 0x4D;
    pub const PAGE_DOWN: u32 = 0x4E;
    pub const RIGHT: u32 = 0x4F;
    pub const LEFT: u32 = 0x50;
    pub const DOWN: u32 = 0x51;
    pub const UP: u32 = 0x52;
}

/// One simulated device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub udid: String,
    pub name: String,
    /// What it runs, as "iOS 27.0".
    pub runtime: String,
    pub state: DeviceState,
    /// Its device type (`com.apple.CoreSimulator.SimDeviceType.iPhone-Duo`),
    /// which says how its screens are shaped (see [`screen_shapes`]).
    pub device_type: String,
    /// The runtime's platform ("iOS", "watchOS", …) and version, for sorting.
    platform: String,
    version: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Booted,
    Booting,
    Shutdown,
    ShuttingDown,
    Other(String),
}

impl DeviceState {
    fn parse(state: &str) -> Self {
        match state {
            "Booted" => Self::Booted,
            "Booting" => Self::Booting,
            "Shutdown" => Self::Shutdown,
            "Shutting Down" => Self::ShuttingDown,
            other => Self::Other(other.to_string()),
        }
    }
}

impl Device {
    pub fn is_booted(&self) -> bool {
        self.state == DeviceState::Booted
    }
}

/// One of a device's built-in screens (a foldable has two).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    /// The device's own number for the screen (simctl's `--display`).
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

/// The outline of one of a device's screens: its corner radii in pixels,
/// clockwise from the top left, as the panel is mounted. A foldable's outer
/// screen has square corners along the hinge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScreenShape {
    pub corners: [f32; 4],
}

impl ScreenShape {
    /// The corners once the picture is turned `turns` quarter turns clockwise.
    pub fn turned(self, turns: u8) -> [f32; 4] {
        let turns = (turns % 4) as usize;
        std::array::from_fn(|corner| self.corners[(corner + 4 - turns) % 4])
    }
}

/// The outlines of a device type's screens, by screen number, from Xcode's
/// description of the device type. Blocking; empty when it can't be read.
pub fn screen_shapes(device_type: &str) -> Vec<(u32, ScreenShape)> {
    if !cfg!(target_os = "macos") || device_type.is_empty() {
        return Vec::new();
    }
    let Some(bundle) = simctl(&["list", "devicetypes", "--json"])
        .ok()
        .and_then(|json| bundle_path(&json, device_type))
    else {
        return Vec::new();
    };
    let capabilities = Path::new(&bundle).join("Contents/Resources/capabilities.plist");
    Command::new("/usr/bin/plutil")
        .args(["-extract", "capabilities.displays", "json", "-o", "-"])
        .arg(capabilities)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| parse_screen_shapes(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

/// Where a device type's bundle is, from `simctl list devicetypes --json`.
fn bundle_path(json: &str, device_type: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .get("devicetypes")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("identifier").and_then(Value::as_str) == Some(device_type))?
        .get("bundlePath")?
        .as_str()
        .map(str::to_string)
}

/// Screen outlines from a device type's `displays` (its capabilities), in
/// pixels: Xcode gives the corner radii in points.
fn parse_screen_shapes(json: &str) -> Vec<(u32, ScreenShape)> {
    let Ok(Value::Array(displays)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    displays
        .iter()
        .filter_map(|display| {
            let number = |key: &str| display.get(key).and_then(Value::as_f64);
            let id = number("screenID")? as u32;
            let scale = number("scale").unwrap_or(1.) as f32;
            let corner = |key: &str| number(key).unwrap_or(0.) as f32 * scale;
            let corners = [
                corner("cornerRadiusUL"),
                corner("cornerRadiusUR"),
                corner("cornerRadiusLR"),
                corner("cornerRadiusLL"),
            ];
            Some((id, ScreenShape { corners }))
        })
        .collect()
}

/// Where Xcode's command-line tools are reached.
pub const XCRUN: &str = "/usr/bin/xcrun";

/// Whether the selected Xcode has `tool` (`simctl`, `mcpbridge`, …).
pub fn xcrun_finds(tool: &str) -> bool {
    cfg!(target_os = "macos")
        && Command::new(XCRUN)
            .args(["--find", tool])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

/// Whether this Mac has Xcode's simulator tools.
pub fn available() -> bool {
    xcrun_finds("simctl")
}

/// The devices Xcode can run, newest OS first.
pub fn devices() -> Result<Vec<Device>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(Vec::new());
    }
    parse_devices(&simctl(&["list", "devices", "--json"])?)
}

/// Starts a device. Starting one that's already running is fine.
pub fn boot(udid: &str) -> Result<(), String> {
    match simctl(&["boot", udid]) {
        Ok(_) => Ok(()),
        Err(error) if error.contains("current state: Booted") => Ok(()),
        Err(error) => Err(error),
    }
}

/// A JPEG of a running device's screen, at its full resolution. A device
/// with several screens needs `display`; without one, the error names them
/// (see [`displays_in`]).
pub fn screenshot(udid: &str, display: Option<u32>) -> Result<Vec<u8>, String> {
    // simctl writes pictures only to a file.
    let path = shot_path(udid);
    let path_arg = path.to_string_lossy().into_owned();
    let display_arg = display.map(|id| format!("--display={id}"));
    let mut args = vec!["io", udid, "screenshot", "--type=jpeg"];
    args.extend(display_arg.as_deref());
    args.push(&path_arg);
    let result =
        simctl(&args).and_then(|_| std::fs::read(&path).map_err(|error| error.to_string()));
    let _ = std::fs::remove_file(&path);
    result
}

/// The screens a screenshot error lists when a device has more than one
/// ("Cannot choose between 2 displays"), in the order simctl gives them.
pub fn displays_in(error: &str) -> Vec<Screen> {
    error
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("--display=")?;
            let mut words = rest.split_whitespace();
            let id = words.next()?.parse().ok()?;
            let words: Vec<&str> = words.collect();
            let (size, name) = words.split_last()?;
            let (width, height) = size.split_once('x')?;
            Some(Screen {
                id,
                name: name.join(" "),
                width: width.parse().ok()?,
                height: height.parse().ok()?,
            })
        })
        .collect()
}

fn shot_path(udid: &str) -> PathBuf {
    let safe: String = udid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    std::env::temp_dir().join(format!("helm-sim-{}-{safe}.jpg", std::process::id()))
}

/// Runs `xcrun simctl` and returns what it printed, or what it complained.
fn simctl(args: &[&str]) -> Result<String, String> {
    let output = Command::new(XCRUN)
        .arg("simctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("couldn't run xcrun simctl: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if error.is_empty() {
            format!("simctl {} failed", args.first().unwrap_or(&""))
        } else {
            error
        })
    }
}

/// The devices in `simctl list devices --json`, leaving out ones whose
/// runtime isn't installed; iOS first, newest version first, then by name.
pub fn parse_devices(json: &str) -> Result<Vec<Device>, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let runtimes = value
        .get("devices")
        .and_then(Value::as_object)
        .ok_or("simctl listed no devices")?;
    let mut devices = Vec::new();
    for (key, list) in runtimes {
        let (platform, version) = runtime(key);
        let runtime = format!(
            "{platform} {}",
            version
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(".")
        );
        for device in list.as_array().into_iter().flatten() {
            if device.get("isAvailable").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let text = |field: &str| {
                device
                    .get(field)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let udid = text("udid");
            if udid.is_empty() {
                continue;
            }
            devices.push(Device {
                udid,
                name: text("name"),
                runtime: runtime.clone(),
                state: DeviceState::parse(&text("state")),
                device_type: text("deviceTypeIdentifier"),
                platform: platform.clone(),
                version: version.clone(),
            });
        }
    }
    devices.sort_by(|a, b| {
        (a.platform != "iOS")
            .cmp(&(b.platform != "iOS"))
            .then_with(|| a.platform.cmp(&b.platform))
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(devices)
}

/// "com.apple.CoreSimulator.SimRuntime.iOS-27-1" → ("iOS", [27, 1]).
fn runtime(key: &str) -> (String, Vec<u32>) {
    let name = key.rsplit('.').next().unwrap_or(key);
    let mut parts = name.split('-');
    let platform = match parts.next().unwrap_or_default() {
        "xrOS" => "visionOS".to_string(),
        other => other.to_string(),
    };
    let version = parts.filter_map(|part| part.parse().ok()).collect();
    (platform, version)
}

/// The device to show first: a running iPhone or iPad on the newest iOS, then
/// any running device, then the first iPhone on the newest iOS.
pub fn default_device(devices: &[Device]) -> Option<&Device> {
    devices
        .iter()
        .find(|device| device.is_booted() && device.platform == "iOS")
        .or_else(|| devices.iter().find(|device| device.is_booted()))
        .or_else(|| {
            devices
                .iter()
                .find(|device| device.platform == "iOS" && device.name.starts_with("iPhone"))
        })
        .or_else(|| devices.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{
      "devices": {
        "com.apple.CoreSimulator.SimRuntime.watchOS-12-0": [
          { "udid": "W1", "name": "Apple Watch Ultra", "state": "Booted", "isAvailable": true }
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-26-4": [
          { "udid": "OLD", "name": "iPhone 17", "state": "Shutdown", "isAvailable": false }
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
          { "udid": "A1", "name": "iPhone 17", "state": "Shutdown", "isAvailable": true }
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-27-1": [
          { "udid": "B2", "name": "iPhone Duo", "state": "Shutdown", "isAvailable": true },
          { "udid": "B1", "name": "iPad Pro", "state": "Booted", "isAvailable": true }
        ]
      }
    }"#;

    #[test]
    fn lists_installed_devices_newest_ios_first() {
        let devices = parse_devices(LIST).unwrap();
        let order: Vec<&str> = devices.iter().map(|device| device.udid.as_str()).collect();
        assert_eq!(order, ["B1", "B2", "A1", "W1"]);
        assert_eq!(devices[0].runtime, "iOS 27.1");
        assert_eq!(devices[3].runtime, "watchOS 12.0");
        assert!(devices[0].is_booted());
        assert_eq!(devices[1].state, DeviceState::Shutdown);
    }

    #[test]
    fn shows_a_running_ios_device_first() {
        let devices = parse_devices(LIST).unwrap();
        assert_eq!(default_device(&devices).unwrap().udid, "B1");
        let none_running: Vec<Device> = devices
            .into_iter()
            .map(|mut device| {
                device.state = DeviceState::Shutdown;
                device
            })
            .collect();
        // Otherwise the first iPhone on the newest iOS.
        assert_eq!(default_device(&none_running).unwrap().udid, "B2");
    }

    #[test]
    fn names_runtimes() {
        assert_eq!(
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-0"),
            ("iOS".into(), vec![27, 0])
        );
        assert_eq!(
            runtime("com.apple.CoreSimulator.SimRuntime.xrOS-3-0"),
            ("visionOS".into(), vec![3, 0])
        );
    }

    #[test]
    fn reads_the_screens_a_device_has() {
        let error = "An error was encountered processing the command \
            (domain=NSPOSIXErrorDomain, code=22):\n\
            Cannot choose between 2 displays. Specify one with --display:\n\
            \t--display=3  LCD-1 (primary-1) 2007x2853\n\
            \t--display=1  LCD (primary) 1398x2034\n\
            Invalid argument";
        let error = error.replace("\\n", "\n").replace("\\t", "\t");
        assert_eq!(
            displays_in(&error),
            [
                Screen {
                    id: 3,
                    name: "LCD-1 (primary-1)".into(),
                    width: 2007,
                    height: 2853
                },
                Screen {
                    id: 1,
                    name: "LCD (primary)".into(),
                    width: 1398,
                    height: 2034
                },
            ]
        );
        assert!(displays_in("No devices are booted.").is_empty());
    }

    #[test]
    fn reads_screen_outlines_in_pixels() {
        let displays = r#"[
            {"screenID": 1, "scale": 3, "cornerRadiusUL": 8, "cornerRadiusUR": 59,
             "cornerRadiusLR": 59, "cornerRadiusLL": 8},
            {"screenID": 2, "displayType": "tvOut"}
        ]"#;
        let shapes = parse_screen_shapes(displays);
        assert_eq!(
            shapes,
            [
                (
                    1,
                    ScreenShape {
                        corners: [24., 177., 177., 24.]
                    }
                ),
                (2, ScreenShape::default()),
            ]
        );
        // Turned a quarter clockwise, the square hinge side is on top.
        assert_eq!(shapes[0].1.turned(1), [24., 24., 177., 177.]);
        assert_eq!(shapes[0].1.turned(4), shapes[0].1.corners);
        let types =
            r#"{"devicetypes": [{"identifier": "x.Duo", "bundlePath": "/D/Duo.simdevicetype"}]}"#;
        assert_eq!(
            bundle_path(types, "x.Duo").as_deref(),
            Some("/D/Duo.simdevicetype")
        );
        assert_eq!(bundle_path(types, "x.Other"), None);
    }

    #[test]
    fn turns_rotated_interfaces_upright() {
        assert_eq!(upright_turns(1), 0);
        assert_eq!(upright_turns(3), 1);
        assert_eq!(upright_turns(2), 2);
        assert_eq!(upright_turns(4), 3);
        assert_eq!(upright_turns(0), 0);
    }

    #[test]
    fn maps_characters_to_keys() {
        assert_eq!(key_usage('a'), Some((0x04, false)));
        assert_eq!(key_usage('Z'), Some((0x1D, true)));
        assert_eq!(key_usage('1'), Some((0x1E, false)));
        assert_eq!(key_usage('0'), Some((0x27, false)));
        assert_eq!(key_usage('!'), Some((0x1E, true)));
        assert_eq!(key_usage(')'), Some((0x27, true)));
        assert_eq!(key_usage('@'), Some((0x1F, true)));
        assert_eq!(key_usage('?'), Some((0x38, true)));
        assert_eq!(key_usage(' '), Some((0x2C, false)));
        assert_eq!(key_usage('é'), None);
    }

    #[test]
    fn rejects_unexpected_output() {
        assert!(parse_devices("{}").is_err());
        assert!(parse_devices("not json").is_err());
    }
}
