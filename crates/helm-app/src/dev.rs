//! Development aids, compiled only with `--features dev-tools`.
//!
//! - `HELM_DEV_PROMPT=<text>|<text>|…`: send each prompt in its own thread at
//!   launch; the first uses the initial thread.
//! - `HELM_DEV_ALLOW=1`: answer permission requests with the first allow option.
//! - `HELM_DEV_RAIL=1`: open the rail; `HELM_DEV_RAIL_TAB=<tab>,<tab>,…` opens
//!   those tabs in order (`changes`, `arch`, `files`, `thread`, `agents`,
//!   `tasks`, `terminal`, `simulator`, `waiting`), so the last one shows;
//!   `arch-full` is `arch` filling the window.
//! - `HELM_DEV_EXPAND=1`: open every diff in the Changes tab.
//! - `HELM_DEV_OPEN_FILE=<relative path>[:line]`: preview a file.
//! - `HELM_DEV_SWARM=<goal>` and `HELM_DEV_SWARM_AGENTS=<n>`: start a swarm of
//!   `n` agents (default 3) on the default harness; an empty goal only opens
//!   the New swarm sheet. `HELM_DEV_SWARM_KIND=peers` makes a mesh swarm;
//!   otherwise a lead runs up to `n` workers. `HELM_DEV_LEAD_MERGES=1` lets
//!   the lead merge without asking. `HELM_DEV_SWARM_MODEL=<model>` and
//!   `HELM_DEV_SWARM_REASONING=<level>` start every agent on that model and
//!   reasoning level, workers included, as when the human chooses what
//!   workers run on; without them, the lead picks (Helm must already know
//!   the harness's settings).
//! - `HELM_DEV_APPROVE_MERGES=1`: approve swarm merges as they're asked for,
//!   and merge a finished swarm into the project's branch.
//! - `HELM_DEV_SIGN_IN=login` or `=key:<value>`: when a thread needs sign-in,
//!   run its login command in the sign-in terminal (closed once the command
//!   ends), or save that API key. Pair with `HELM_SECRETS_IN_MEMORY=1`.
//! - `HELM_DEV_THREADS=<op>,<op>,…`: from 1.5 s after launch, one every
//!   300 ms: `archive` (the open thread), `show` (open every Archived list),
//!   `restore` or `delete` (the most recently archived thread, without asking),
//!   or `confirm` (ask to delete it). Clicks go through `HELM_DEV_CLICK`.
//! - `HELM_DEV_BOARD=<op>@<ms>;…`: on the active project's board at those
//!   times after launch: `add:<title>[:<detail>]`, `allow:<command>`,
//!   `auto`, `ask`, `delegate[:off]`,
//!   `seats:<harness>[=<model>],…`, `agent:T1[:<harness>[=<model>]]`,
//!   `after:T2[:T1,…]` (what it waits for), `cancel:T1`, `start`, `approve:T1`,
//!   `answer:T1:<option>` (from 0), `back:T1:<what to change>`, `merge:T1`,
//!   `show[:T1]`, `new`, `settings`, `import`, or `stages` to print where each
//!   issue is.
//! - `HELM_DEV_CTO=<op>@<ms>;…`: on the CTO's page: `open`,
//!   `agent:<harness>[=<model>]`, `exclude:<project>`, `include:<project>`,
//!   `start`, `pause`, `resume`, `forget`, `records`, `check`, `sources`,
//!   `select:<record>`, `search:<words>`, `edit`, `work[:off]`, `again`,
//!   `rulings`, `overrule[:<option>]` (the newest that can be; without an
//!   option its form opens), `decided` to print the rulings, `log` to print
//!   the log of decisions, `clearlog`, or `stage` to print how far it is.
//! - `HELM_DEV_HISTORY=<dir>`: learn from the made-up sessions in
//!   `<dir>/claude` and `<dir>/codex` instead of the real ones.
//! - `HELM_DEV_RESUME=1`: resume swarms that came back paused.
//! - `HELM_DEV_ARCHIVE=1`: archive finished swarms at startup.
//! - `HELM_DEV_DELETE_SWARMS=1`: delete every swarm at startup, without asking.
//! - `HELM_DEV_WRAP_UP=1`: when a swarm's board is all done, finish it,
//!   combine a peer swarm's branches, and merge it into the project's branch.
//! - `HELM_DEV_SETTINGS=1`: open the Agents settings page; any other value
//!   opens its registry tab searching for that text (`*` for everything).
//! - `HELM_DEV_REMOTE=<file>`: turn remote access on for this run, write a
//!   pairing code to that file (a new one after each phone), and pair
//!   whatever uses it without asking. Phones connect on the same network
//!   only, unless `HELM_DEV_REMOTE_RELAY=public` or a relay's address says
//!   otherwise. Use it with `HELM_SECRETS_IN_MEMORY=1`.
//! - `HELM_DEV_REMOTE_ASK=1`: ask before pairing after all, as usual.
//! - `HELM_DEV_REMOTE_REMOVE_AT=<ms>`: remove every paired phone then.
//! - `HELM_DEV_REMOTE_SETTINGS=1`: open the Remote access settings.
//! - `HELM_DEV_PALETTE=<query>`: open the command palette with that query
//!   (use `HELM_DEV_PALETTE=` for an empty one).
//! - `HELM_DEV_SNAPSHOT=<dir>` and `HELM_DEV_SNAPSHOT_AT=<ms,ms,…>`: render the
//!   window offscreen to `<dir>/snapshot-<ms>.png` at those times after launch.
//! - `HELM_DEV_ABOUT=1`: open the About window at launch; snapshots also
//!   render it, to `<dir>/about-<ms>.png`.
//! - `HELM_DEV_CLICK=<x>,<y>@<ms>;…`: move the mouse to window point (x, y),
//!   in logical pixels, and click there at that time after launch. `<x>,<y>~<ms>`
//!   only moves the mouse (to show hover states or open a submenu), and
//!   `<x>,<y>#<ms>` right-clicks. `<x>,<y>><ms>` presses the left button and
//!   holds it, so the moves after it drag, and `<x>,<y><<ms>` lets go.
//!   `<x>,<y>&<ms>` double-clicks, and `<x>,<y>%<dy>@<ms>` scrolls by `dy`
//!   pixels there (negative goes down).
//! - `HELM_DEV_DRAFT=<text>@<ms>`: put that text in the active composer at
//!   that time after launch (`\n` for a line break).
//! - `HELM_DEV_DROP=<path>|<path>|…@<ms>`: drag those files over the middle of
//!   the window then, and drop them there half a second later.
//! - `HELM_DEV_PASTE=<path>@<ms>;…`: paste into the active composer then, as
//!   though the picture at that path was on the clipboard, or with
//!   `files:<path>|<path>…`, as though those files were copied in the Finder.
//!   The real clipboard is left alone.
//! - `HELM_DEV_REMOVE_PROJECT=<name>`: remove that project at launch, without
//!   asking (the confirmation is a native dialog).
//! - `HELM_DEV_QUIT_AFTER=<ms>`: quit the app after that long.
//! - `HELM_DEV_CLOSE_AT=<ms>`: press the window's close button then (macOS),
//!   and `HELM_DEV_QUIT_AT=<ms>`: choose Quit Helm then. With remote access on
//!   the first only hides Helm, and the second asks.
//! - `HELM_DEV_TYPE=<text>@<ms>;…`: type that text into whatever has the
//!   keyboard at that time after launch (`\n` presses Enter; `{up}`,
//!   `{down}`, `{tab}` and `{esc}` press those keys).
//! - `HELM_DEV_SWITCH=<harness id>@<ms>`: switch the active thread's agent
//!   then; `HELM_DEV_SEND=<text>@<ms>` sends a message in it then.
//! - `HELM_DEV_SIM_DEVICE=<udid>`: the Simulator tab shows that device first.
//! - `HELM_DEV_INSTALL=<ms>`: the fake agent needs downloading first, and the
//!   pretend download takes that long.
//! - `HELM_DEV_BACKGROUND=1`: open the window hidden and leave Helm behind
//!   the app in front, as if the human had switched away, to try
//!   notifications and the Dock badge. Notifications post only from an app
//!   bundle; `HELM_LOG=helm=debug` logs what would be posted.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{AnyWindowHandle, App, Context, Entity, Window};

use crate::workspace::Workspace;

/// Whether Helm starts out of sight (`HELM_DEV_BACKGROUND=1`).
pub fn starts_hidden() -> bool {
    std::env::var("HELM_DEV_BACKGROUND").is_ok_and(|value| value == "1")
}

pub fn install(window: AnyWindowHandle, workspace: Entity<Workspace>, cx: &mut App) {
    let flag = |name: &str| std::env::var(name).is_ok_and(|value| value == "1");
    let prompts: Vec<String> = std::env::var("HELM_DEV_PROMPT")
        .map(|value| value.split('|').map(str::to_string).collect())
        .unwrap_or_default();
    let (allow, rail) = (flag("HELM_DEV_ALLOW"), flag("HELM_DEV_RAIL"));
    if !prompts.is_empty() || rail {
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.dev_send_prompts(prompts, allow, rail, window, cx)
            })
        });
    }

    if let Ok(udid) = std::env::var("HELM_DEV_SIM_DEVICE") {
        crate::simulator::view(cx).update(cx, |view, cx| view.select(udid, cx));
    }

    let tab = std::env::var("HELM_DEV_RAIL_TAB").ok();
    let file = std::env::var("HELM_DEV_OPEN_FILE").ok();
    if tab.is_some() || file.is_some() {
        workspace.update(cx, |workspace, cx| workspace.dev_show(tab, file, cx));
    }

    if let Ok(goal) = std::env::var("HELM_DEV_SWARM") {
        let kind = if std::env::var("HELM_DEV_SWARM_KIND").is_ok_and(|value| value == "peers") {
            helm_core::swarm::SwarmKind::Mesh
        } else {
            helm_core::swarm::SwarmKind::Orchestrated
        };
        let agents = std::env::var("HELM_DEV_SWARM_AGENTS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3);
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.dev_swarm(goal, kind, agents, window, cx)
            })
        });
    }

    if flag("HELM_DEV_APPROVE_MERGES")
        && let Some(swarms) = crate::swarms::swarms(cx)
    {
        let mut merged_into_base = std::collections::HashSet::new();
        cx.observe(&swarms, move |swarms, cx| {
            let (requests, finished): (Vec<_>, Vec<_>) = {
                let state = swarms.read(cx);
                let finished = state
                    .all()
                    .filter(|swarm| {
                        swarm.state == helm_core::swarm::SwarmState::Finished
                            && swarm.integration.is_some()
                    })
                    .map(|swarm| swarm.id)
                    .collect();
                (state.merge_requests(), finished)
            };
            for (swarm, request) in requests {
                swarms.update(cx, |swarms, cx| {
                    swarms.approve_merge(swarm, &request.handle, None, cx)
                });
            }
            for swarm in finished {
                if merged_into_base.insert(swarm) {
                    swarms.update(cx, |swarms, cx| swarms.merge_into_base(swarm, cx));
                }
            }
        })
        .detach();
    }

    if flag("HELM_DEV_WRAP_UP")
        && let Some(swarms) = crate::swarms::swarms(cx)
    {
        let mut merged = std::collections::HashSet::new();
        cx.observe(&swarms, move |swarms, cx| {
            use helm_core::swarm::{SwarmKind, SwarmState};
            let steps: Vec<(helm_core::SwarmId, u8)> = swarms
                .read(cx)
                .all()
                .filter_map(|swarm| {
                    let counts = swarm.board.counts();
                    let done = counts.total() > 0 && counts.done == counts.total();
                    match swarm.state {
                        SwarmState::Running if done => Some((swarm.id, 0)),
                        SwarmState::Finished
                            if swarm.kind == SwarmKind::Mesh && !swarm.combined() =>
                        {
                            Some((swarm.id, 1))
                        }
                        SwarmState::Finished => Some((swarm.id, 2)),
                        _ => None,
                    }
                })
                .collect();
            for (swarm, step) in steps {
                match step {
                    0 => swarms.update(cx, |swarms, cx| swarms.finish(swarm, cx)),
                    1 => swarms.update(cx, |swarms, cx| swarms.combine(swarm, cx)),
                    _ => {
                        if merged.insert(swarm) {
                            swarms.update(cx, |swarms, cx| swarms.merge_into_base(swarm, cx))
                        }
                    }
                }
            }
        })
        .detach();
    }

    if flag("HELM_DEV_ARCHIVE")
        && let Some(swarms) = crate::swarms::swarms(cx)
    {
        let finished: Vec<_> = swarms
            .read(cx)
            .all()
            .filter(|swarm| swarm.state == helm_core::swarm::SwarmState::Finished)
            .map(|swarm| swarm.id)
            .collect();
        for id in finished {
            swarms.update(cx, |swarms, cx| swarms.archive(id, cx));
        }
    }

    if flag("HELM_DEV_DELETE_SWARMS")
        && let Some(swarms) = crate::swarms::swarms(cx)
    {
        let all: Vec<_> = swarms.read(cx).all().map(|swarm| swarm.id).collect();
        for id in all {
            swarms.update(cx, |swarms, cx| swarms.delete(id, cx));
        }
    }

    if let Ok(ops) = std::env::var("HELM_DEV_THREADS") {
        let workspace = workspace.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            for op in ops.split(',').map(str::trim).filter(|op| !op.is_empty()) {
                let _ = window.update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.dev_thread_op(op, window, cx))
                });
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
            }
        })
        .detach();
    }

    if let Ok(route) = std::env::var("HELM_DEV_SIGN_IN") {
        let workspace = workspace.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let alive = window.update(cx, |_, _, cx| {
                    workspace.update(cx, |workspace, cx| workspace.dev_sign_in(&route, cx))
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    if flag("HELM_DEV_RESUME")
        && let Some(swarms) = crate::swarms::swarms(cx)
    {
        let paused: Vec<_> = swarms
            .read(cx)
            .paused()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        for id in paused {
            swarms.update(cx, |swarms, cx| swarms.resume(id, cx));
        }
    }

    if let Ok(value) = std::env::var("HELM_DEV_SETTINGS") {
        let query = match value.as_str() {
            "1" => None,
            "*" => Some(String::new()),
            other => Some(other.to_string()),
        };
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.dev_settings(query, window, cx)
            })
        });
    }

    if let Ok(file) = std::env::var("HELM_DEV_REMOTE")
        && let Some(remote) = crate::remote::remote(cx)
    {
        use helm_remote::net::Relay;
        let relay = match std::env::var("HELM_DEV_REMOTE_RELAY").as_deref() {
            Ok("public") => Relay::Public,
            Ok(url) => Relay::Own(url.to_string()),
            Err(_) => Relay::Off,
        };
        remote.update(cx, |remote, cx| {
            remote.dev_start(file.into(), relay, flag("HELM_DEV_REMOTE_ASK"), cx)
        });
    }

    if flag("HELM_DEV_REMOTE_SETTINGS") {
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.show_remote_settings(window, cx)
            })
        });
    }

    if let Ok(query) = std::env::var("HELM_DEV_PALETTE") {
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.dev_palette(query, window, cx))
        });
    }

    if let Ok(ops) = std::env::var("HELM_DEV_BOARD") {
        for op in ops.split(';') {
            let Some((op, at)) = op.rsplit_once('@') else {
                continue;
            };
            let (op, at) = (op.trim().to_string(), at.trim().parse().unwrap_or(0));
            after(at, window, &workspace, cx, move |workspace, window, cx| {
                workspace.dev_board(&op, window, cx)
            });
        }
    }

    if let Ok(ops) = std::env::var("HELM_DEV_CTO") {
        for op in ops.split(';') {
            let Some((op, at)) = op.rsplit_once('@') else {
                continue;
            };
            let (op, at) = (op.trim().to_string(), at.trim().parse().unwrap_or(0));
            after(at, window, &workspace, cx, move |workspace, window, cx| {
                workspace.dev_cto(&op, window, cx)
            });
        }
    }

    if let Some((text, at)) = timed("HELM_DEV_DRAFT", Some(1000)) {
        after(at, window, &workspace, cx, move |workspace, window, cx| {
            workspace.dev_set_draft(&text, window, cx)
        });
    }

    if let Some((paths, at)) = timed("HELM_DEV_DROP", None) {
        let paths: Vec<PathBuf> = paths.split('|').map(PathBuf::from).collect();
        drop_files(paths, at, window, cx);
    }

    if let Ok(pastes) = std::env::var("HELM_DEV_PASTE") {
        for paste in pastes.split(';') {
            let Some((what, at)) = paste
                .rsplit_once('@')
                .and_then(|(what, at)| Some((what.to_string(), at.trim().parse().ok()?)))
            else {
                continue;
            };
            after(
                at,
                window,
                &workspace,
                cx,
                move |workspace, window, cx| match clipboard(&what) {
                    Ok(item) => workspace.dev_paste(&item, window, cx),
                    Err(error) => eprintln!("helm-dev: paste {what}: {error}"),
                },
            );
        }
    }

    if let Ok(name) = std::env::var("HELM_DEV_REMOVE_PROJECT") {
        after(500, window, &workspace, cx, move |workspace, window, cx| {
            workspace.dev_remove_project(&name, window, cx)
        });
    }

    if let Ok(clicks) = std::env::var("HELM_DEV_CLICK") {
        #[derive(Clone, Copy)]
        enum Press {
            Click(gpui_kit::MouseButton),
            Double,
            Move,
            Hold,
            Release,
            Scroll(f32),
        }
        let clicks: Vec<(f32, f32, u64, Press)> = clicks
            .split(';')
            .filter_map(|click| {
                use gpui_kit::MouseButton;
                let (point, at, press) = if let Some((scroll, at)) = click.split_once('@')
                    && let Some((point, dy)) = scroll.split_once('%')
                {
                    (point, at, Press::Scroll(dy.trim().parse().ok()?))
                } else if let Some((point, at)) = click.split_once('@') {
                    (point, at, Press::Click(MouseButton::Left))
                } else if let Some((point, at)) = click.split_once('#') {
                    (point, at, Press::Click(MouseButton::Right))
                } else if let Some((point, at)) = click.split_once('&') {
                    (point, at, Press::Double)
                } else if let Some((point, at)) = click.split_once('>') {
                    (point, at, Press::Hold)
                } else if let Some((point, at)) = click.split_once('<') {
                    (point, at, Press::Release)
                } else {
                    let (point, at) = click.split_once('~')?;
                    (point, at, Press::Move)
                };
                let (x, y) = point.split_once(',')?;
                Some((
                    x.trim().parse().ok()?,
                    y.trim().parse().ok()?,
                    at.trim().parse().ok()?,
                    press,
                ))
            })
            .collect();
        cx.spawn(async move |cx| {
            let mut elapsed = 0;
            let mut held = false;
            for (x, y, at, press) in clicks {
                cx.background_executor()
                    .timer(Duration::from_millis(at.saturating_sub(elapsed)))
                    .await;
                elapsed = at;
                let _ = window.update(cx, |_, window, cx| {
                    use gpui_kit::{
                        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
                        point, px,
                    };
                    let position = point(px(x), px(y));
                    let down = |button, count, window: &mut gpui_kit::Window, cx: &mut App| {
                        window.dispatch_event(
                            PlatformInput::MouseDown(MouseDownEvent {
                                button,
                                position,
                                click_count: count,
                                ..Default::default()
                            }),
                            cx,
                        );
                    };
                    let up = |button, count, window: &mut gpui_kit::Window, cx: &mut App| {
                        window.dispatch_event(
                            PlatformInput::MouseUp(MouseUpEvent {
                                button,
                                position,
                                click_count: count,
                                ..Default::default()
                            }),
                            cx,
                        );
                    };
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position,
                            pressed_button: held.then_some(MouseButton::Left),
                            ..Default::default()
                        }),
                        cx,
                    );
                    // As on screen, a frame is drawn before the press, so what's
                    // under the pointer knows it's hovered. A wheel turns with
                    // the pointer still, one frame per step, like a trackpad.
                    if !matches!(press, Press::Scroll(_)) {
                        window.draw(cx).clear(cx);
                    }
                    match press {
                        Press::Click(button) => {
                            down(button, 1, window, cx);
                            up(button, 1, window, cx);
                        }
                        Press::Double => {
                            for count in 1..=2 {
                                down(MouseButton::Left, count, window, cx);
                                up(MouseButton::Left, count, window, cx);
                                window.draw(cx).clear(cx);
                            }
                        }
                        Press::Hold => {
                            down(MouseButton::Left, 1, window, cx);
                            held = true;
                        }
                        Press::Release => {
                            up(MouseButton::Left, 1, window, cx);
                            held = false;
                        }
                        Press::Move => {}
                        Press::Scroll(dy) => {
                            window.dispatch_event(
                                PlatformInput::Scroll(gpui_kit::ScrollEvent {
                                    position,
                                    delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(dy))),
                                    modifiers: Default::default(),
                                    touch_phase: Default::default(),
                                    source: Default::default(),
                                }),
                                cx,
                            );
                        }
                    }
                    // Offscreen windows aren't redrawn on their own; paint a
                    // frame so what the click opened can be hovered and hit.
                    window.draw(cx).clear(cx);
                });
            }
        })
        .detach();
    }

    if let Some((harness, at)) = timed("HELM_DEV_SWITCH", None) {
        after(at, window, &workspace, cx, move |workspace, _, cx| {
            workspace.dev_switch_agent(&harness, cx)
        });
    }
    if let Some((text, at)) = timed("HELM_DEV_SEND", None) {
        after(at, window, &workspace, cx, move |workspace, _, cx| {
            workspace.dev_send(&text, cx)
        });
    }

    if let Ok(typing) = std::env::var("HELM_DEV_TYPE") {
        let typing: Vec<(String, u64)> = typing
            .split(';')
            .filter_map(|part| {
                let (text, at) = part.rsplit_once('@')?;
                Some((text.replace("\\n", "\n"), at.trim().parse().ok()?))
            })
            .collect();
        cx.spawn(async move |cx| {
            let mut elapsed = 0;
            for (text, at) in typing {
                cx.background_executor()
                    .timer(Duration::from_millis(at.saturating_sub(elapsed)))
                    .await;
                elapsed = at;
                // As though typed: key bindings first, then text for a text
                // field when nothing took the key. Each key is its own update,
                // so what one key sets off is done before the next.
                for keystroke in typed_keys(&text) {
                    let _ = window.update(cx, |_, window, cx| {
                        window.dispatch_keystroke(keystroke.clone(), cx);
                    });
                    // Buttons are pressed as the key comes up.
                    let _ = window.update(cx, |_, window, cx| {
                        let up = gpui_kit::KeyUpEvent { keystroke };
                        window.dispatch_event(gpui_kit::PlatformInput::KeyUp(up), cx);
                    });
                    let _ = window.update(cx, |_, window, cx| window.draw(cx).clear(cx));
                }
            }
        })
        .detach();
    }

    if std::env::var("HELM_DEV_ABOUT").is_ok_and(|value| value == "1") {
        crate::about::open(cx);
    }

    if let Ok(dir) = std::env::var("HELM_DEV_SNAPSHOT") {
        let dir = PathBuf::from(dir);
        let times: Vec<u64> = std::env::var("HELM_DEV_SNAPSHOT_AT")
            .unwrap_or_else(|_| "1500".into())
            .split(',')
            .filter_map(|value| value.trim().parse().ok())
            .collect();
        cx.spawn(async move |cx| {
            let mut elapsed = 0;
            for at in times {
                cx.background_executor()
                    .timer(Duration::from_millis(at.saturating_sub(elapsed)))
                    .await;
                elapsed = at;
                let about = cx.update(|cx| crate::about::window(cx));
                let shots = std::iter::once((window, "snapshot"))
                    .chain(about.map(|about| (about, "about")));
                for (window, name) in shots {
                    let path = dir.join(format!("{name}-{at}.png"));
                    // Occluded or offscreen windows are not redrawn by the
                    // display link, so produce a fresh frame before capturing.
                    let result = window.update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                        window.render_to_image()
                    });
                    match result {
                        Ok(Ok(image)) => match image.save(&path) {
                            Ok(()) => eprintln!("helm-dev: wrote {}", path.display()),
                            Err(error) => {
                                eprintln!("helm-dev: save {}: {error}", path.display())
                            }
                        },
                        Ok(Err(error)) => eprintln!("helm-dev: render failed: {error}"),
                        Err(error) => eprintln!("helm-dev: window gone: {error}"),
                    }
                }
            }
        })
        .detach();
    }

    let at = |name: &str| {
        let ms = std::env::var(name).ok()?.parse::<u64>().ok()?;
        Some(Duration::from_millis(ms))
    };
    if let Some(at) = at("HELM_DEV_CLOSE_AT") {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(at).await;
            press_close();
        })
        .detach();
    }
    if let Some(at) = at("HELM_DEV_REMOTE_REMOVE_AT")
        && let Some(remote) = crate::remote::remote(cx)
    {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(at).await;
            remote.update(cx, |remote, cx| {
                for device in remote.devices.clone() {
                    remote.remove_device(&device.id, cx);
                }
            });
        })
        .detach();
    }
    if let Some(at) = at("HELM_DEV_QUIT_AT") {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(at).await;
            cx.update(crate::remote::quit);
        })
        .detach();
    }

    if let Some(ms) = std::env::var("HELM_DEV_QUIT_AFTER")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}

/// `<value>@<ms>` from `variable`; the time may be left out when there's
/// a `default`.
fn timed(variable: &str, default: Option<u64>) -> Option<(String, u64)> {
    let value = std::env::var(variable).ok()?;
    match value.rsplit_once('@') {
        Some((text, at)) => Some((text.to_string(), at.trim().parse().ok().or(default)?)),
        None => Some((value, default?)),
    }
}

/// Runs `f` on the workspace `ms` after launch.
fn after(
    ms: u64,
    window: AnyWindowHandle,
    workspace: &Entity<Workspace>,
    cx: &mut App,
    f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let workspace = workspace.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(ms))
            .await;
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| f(workspace, window, cx))
        });
    })
    .detach();
}

/// Drags files from elsewhere over the middle of the window, `ms` after
/// launch, and drops them.
fn drop_files(paths: Vec<PathBuf>, ms: u64, window: AnyWindowHandle, cx: &mut App) {
    use gpui_kit::{ExternalPaths, FileDropEvent, MouseButton, MouseUpEvent, PlatformInput, point};

    let send =
        move |event: fn(gpui_kit::Point<gpui_kit::Pixels>, ExternalPaths) -> PlatformInput,
              paths: ExternalPaths,
              cx: &mut gpui_kit::AsyncApp| {
            let _ = window.update(cx, |_, window, cx| {
                let size = window.viewport_size();
                let middle = point(size.width / 2., size.height / 2.);
                window.draw(cx).clear(cx);
                window.dispatch_event(event(middle, paths), cx);
                window.draw(cx).clear(cx);
            });
        };
    cx.spawn(async move |cx| {
        let paths = ExternalPaths(paths.into_iter().collect());
        cx.background_executor()
            .timer(Duration::from_millis(ms))
            .await;
        send(
            |position, paths| PlatformInput::FileDrop(FileDropEvent::Entered { position, paths }),
            paths,
            cx,
        );
        cx.background_executor()
            .timer(Duration::from_millis(500))
            .await;
        // What a drop becomes (`FileDropEvent::Submit`), without bringing
        // Helm to the front.
        send(
            |position, _| {
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                })
            },
            ExternalPaths::default(),
            cx,
        );
    })
    .detach();
}

/// A clipboard with the picture at a path, or with `files:` and paths.
fn clipboard(what: &str) -> std::io::Result<gpui_kit::ClipboardItem> {
    use gpui_kit::{ClipboardEntry, ClipboardString, ExternalPaths, Image, ImageFormat};

    let entries = match what.strip_prefix("files:") {
        // The Finder adds the names as text.
        Some(files) => vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(
                files.split('|').map(PathBuf::from).collect(),
            )),
            ClipboardEntry::String(ClipboardString::new(files.to_string())),
        ],
        None => vec![ClipboardEntry::Image(Image::from_bytes(
            ImageFormat::Png,
            std::fs::read(what)?,
        ))],
    };
    Ok(gpui_kit::ClipboardItem { entries })
}

static FAKE_INSTALLED: AtomicBool = AtomicBool::new(false);

fn install_delay(id: &str) -> Option<Duration> {
    let ms = std::env::var("HELM_DEV_INSTALL").ok()?.parse().ok()?;
    (id == "fake").then(|| Duration::from_millis(ms))
}

/// With `HELM_DEV_INSTALL`, the fake agent needs downloading until it has been.
pub fn pretend_installable(id: &str) -> Option<helm_harness::Availability> {
    install_delay(id)
        .filter(|_| !FAKE_INSTALLED.load(Ordering::SeqCst))
        .map(|_| helm_harness::Availability::Installable {
            version: "1.0-dev".into(),
        })
}

/// The fake agent's pretend download, when one is set up: true once it's
/// done. Blocking.
pub fn pretend_install(id: &str) -> bool {
    let Some(delay) = install_delay(id) else {
        return false;
    };
    std::thread::sleep(delay);
    FAKE_INSTALLED.store(true, Ordering::SeqCst);
    true
}

/// The keystrokes that type `text`: a key per character, Enter for a line
/// break, and the named key for `{up}`, `{down}`, `{tab}` or `{esc}`.
fn typed_keys(text: &str) -> Vec<gpui_kit::Keystroke> {
    const NAMED: &[(&str, &str)] = &[
        ("{up}", "up"),
        ("{down}", "down"),
        ("{tab}", "tab"),
        ("{esc}", "escape"),
    ];
    let mut keys = Vec::new();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if let Some((token, key)) = NAMED.iter().find(|(token, _)| rest.starts_with(token)) {
            keys.push(gpui_kit::Keystroke {
                key: (*key).into(),
                ..Default::default()
            });
            rest = &rest[token.len()..];
            continue;
        }
        keys.push(if ch == '\n' {
            gpui_kit::Keystroke {
                key: "enter".into(),
                ..Default::default()
            }
        } else {
            gpui_kit::Keystroke {
                key: ch.to_string(),
                key_char: Some(ch.to_string()),
                ..Default::default()
            }
        });
        rest = &rest[ch.len_utf8()..];
    }
    keys
}

/// Presses the close button of Helm's first window.
#[cfg(target_os = "macos")]
fn press_close() {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;

    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let none: Option<&AnyObject> = None;
    // SAFETY: these are the methods' documented signatures, on the main thread.
    unsafe {
        let windows: Retained<AnyObject> = msg_send![&*app, windows];
        let window: Option<Retained<AnyObject>> = msg_send![&*windows, firstObject];
        if let Some(window) = window {
            let _: () = msg_send![&*window, performClose: none];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn press_close() {}
