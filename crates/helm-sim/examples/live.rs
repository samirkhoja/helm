//! Prints how many frames a simulator's screen sends in a few seconds:
//! `cargo run -p helm-sim --example live -- <udid> [seconds]`.

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut args = std::env::args().skip(1);
    let udid = args.next().expect("usage: live <udid> [seconds]");
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    let frames = Arc::new(AtomicUsize::new(0));
    let seen = frames.clone();
    let live = helm_sim::LiveDevice::open(&udid, move |frame| {
        if seen.fetch_add(1, Ordering::Relaxed) == 0 {
            let buffer = &frame.0;
            println!(
                "first frame: {}x{} format {:#x}",
                objc2_core_video::CVPixelBufferGetWidth(buffer),
                objc2_core_video::CVPixelBufferGetHeight(buffer),
                objc2_core_video::CVPixelBufferGetPixelFormatType(buffer)
            );
        }
    })
    .unwrap_or_else(|error| panic!("couldn't open: {error}"));
    println!(
        "screens: {:?}, showing {}",
        live.screens(),
        live.current_screen()
    );
    // Optional input: `tap <x> <y>` (fractions), `type <text>`, `home`, `lock`.
    let rest: Vec<String> = args.collect();
    match rest.first().map(String::as_str) {
        Some("tap") => {
            let x: f64 = rest[1].parse().unwrap();
            let y: f64 = rest[2].parse().unwrap();
            live.touch(x, y, true);
            live.touch(x, y, false);
            println!("tapped {x},{y} (input: {})", live.has_input());
        }
        Some("type") => live.type_text(&rest[1..].join(" ")),
        Some("home") => live.press(helm_sim::Button::Home),
        Some("lock") => live.press(helm_sim::Button::Lock),
        _ => {}
    }
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    println!("frames in {seconds}s: {}", frames.load(Ordering::Relaxed));
    drop(live);
    println!("closed");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
