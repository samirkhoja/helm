//! App-wide actions, key bindings and the native menu.

use gpui_kit::{App, KeyBinding, Menu, MenuItem, actions};

actions!(
    helm,
    [
        Quit,
        OpenProject,
        NewThread,
        CloseThread,
        ToggleSidebar,
        ToggleRail,
        ToggleBoard,
        StopTurn,
        PreviousThread,
        NextThread,
        FocusComposer,
        Dismiss,
        OpenPalette,
        NewSwarm,
        OpenSettings,
        About,
        RevealLogs,
    ]
);

/// `cmd-…` on macOS, `ctrl-…` elsewhere.
#[cfg(target_os = "macos")]
macro_rules! primary {
    ($keys:literal) => {
        concat!("cmd-", $keys)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! primary {
    ($keys:literal) => {
        concat!("ctrl-", $keys)
    };
}

#[cfg(target_os = "macos")]
const REVEAL_LOGS: &str = "Reveal Logs in Finder";
#[cfg(not(target_os = "macos"))]
const REVEAL_LOGS: &str = "Show Logs Folder";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(primary!("q"), Quit, None),
        KeyBinding::new(primary!("o"), OpenProject, None),
        KeyBinding::new(primary!("n"), NewThread, None),
        KeyBinding::new(primary!("shift-n"), NewSwarm, None),
        KeyBinding::new(primary!(","), OpenSettings, None),
        KeyBinding::new(primary!("w"), CloseThread, None),
        KeyBinding::new(primary!("b"), ToggleSidebar, None),
        KeyBinding::new(primary!("alt-b"), ToggleRail, None),
        KeyBinding::new(primary!("shift-b"), ToggleBoard, None),
        KeyBinding::new(primary!("."), StopTurn, None),
        KeyBinding::new(primary!("shift-["), PreviousThread, None),
        KeyBinding::new(primary!("shift-]"), NextThread, None),
        KeyBinding::new(primary!("l"), FocusComposer, None),
        KeyBinding::new(primary!("k"), OpenPalette, None),
        KeyBinding::new(primary!("p"), OpenPalette, None),
        KeyBinding::new("escape", Dismiss, Some("Workspace")),
        KeyBinding::new("escape", Dismiss, Some("About")),
    ]);

    cx.on_action(|_: &Quit, cx| crate::remote::quit(cx));
    cx.on_action(|_: &About, cx| crate::about::open(cx));
    cx.on_action(|_: &RevealLogs, cx| crate::logging::reveal(cx));
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();

    cx.set_menus([
        Menu {
            name: "Helm".into(),
            items: vec![
                MenuItem::action("About Helm", About),
                MenuItem::separator(),
                MenuItem::action("Agents…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Helm", Quit),
            ],
            disabled: false,
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Thread", NewThread),
                MenuItem::action("New Swarm…", NewSwarm),
                MenuItem::action("Open Project…", OpenProject),
                MenuItem::separator(),
                MenuItem::action("Close Thread", CloseThread),
            ],
            disabled: false,
        },
        Menu {
            name: "Thread".into(),
            items: vec![
                MenuItem::action("Stop", StopTurn),
                MenuItem::action("Focus Composer", FocusComposer),
                MenuItem::separator(),
                MenuItem::action("Previous Thread", PreviousThread),
                MenuItem::action("Next Thread", NextThread),
            ],
            disabled: false,
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Command Palette…", OpenPalette),
                MenuItem::separator(),
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Toggle Rail", ToggleRail),
                MenuItem::action("Board", ToggleBoard),
            ],
            disabled: false,
        },
        Menu {
            name: "Help".into(),
            items: vec![MenuItem::action(REVEAL_LOGS, RevealLogs)],
            disabled: false,
        },
    ]);
}
