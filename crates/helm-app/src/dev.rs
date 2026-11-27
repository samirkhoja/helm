//! Development aids, compiled only with `--features dev-tools`.
//!
//! - `HELM_DEV_PROMPT=<text>|<text>|…`: send each prompt in its own thread at
//!   launch; the first uses the initial thread.
//! - `HELM_DEV_ALLOW=1`: answer permission requests with the first allow option.
//! - `HELM_DEV_RAIL=1`: open the rail; `HELM_DEV_RAIL_TAB=changes|files|thread`
//!   picks its tab.
//! - `HELM_DEV_EXPAND=1`: open every diff in the Changes tab.
//! - `HELM_DEV_OPEN_FILE=<relative path>[:line]`: preview a file.
//! - `HELM_DEV_SWARM=<goal>` and `HELM_DEV_SWARM_AGENTS=<n>`: start a swarm of
//!   `n` agents (default 3) on the default harness; an empty goal only opens
//!   the New swarm sheet. `HELM_DEV_SWARM_KIND=peers` makes a mesh swarm;
//!   otherwise a lead runs up to `n` workers. `HELM_DEV_LEAD_MERGES=1` lets
//!   the lead merge without asking.
//! - `HELM_DEV_APPROVE_MERGES=1`: approve swarm merges as they're asked for,
//!   and merge a finished swarm into the project's branch.
//! - `HELM_DEV_RESUME=1`: resume swarms that came back paused.
//! - `HELM_DEV_ARCHIVE=1`: archive finished swarms at startup.
//! - `HELM_DEV_WRAP_UP=1`: when a swarm's board is all done, finish it,
//!   combine a peer swarm's branches, and merge it into the project's branch.
//! - `HELM_DEV_SETTINGS=1`: open the Agents settings page; any other value
//!   opens its registry tab searching for that text (`*` for everything).
//! - `HELM_DEV_PALETTE=<query>`: open the command palette with that query
//!   (use `HELM_DEV_PALETTE=` for an empty one).
//! - `HELM_DEV_SNAPSHOT=<dir>` and `HELM_DEV_SNAPSHOT_AT=<ms,ms,…>`: render the
//!   window offscreen to `<dir>/snapshot-<ms>.png` at those times after launch.
//! - `HELM_DEV_QUIT_AFTER=<ms>`: quit the app after that long.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::{AnyWindowHandle, App, Entity};

use crate::workspace::Workspace;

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
                    swarms.approve_merge(swarm, &request.handle, cx)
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

    if let Ok(query) = std::env::var("HELM_DEV_PALETTE") {
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.dev_palette(query, window, cx))
        });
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
                let path = dir.join(format!("snapshot-{at}.png"));
                // Occluded or offscreen windows are not redrawn by the display
                // link, so produce a fresh frame before capturing it.
                let result = window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.render_to_image()
                });
                match result {
                    Ok(Ok(image)) => match image.save(&path) {
                        Ok(()) => eprintln!("helm-dev: wrote {}", path.display()),
                        Err(error) => eprintln!("helm-dev: save {}: {error}", path.display()),
                    },
                    Ok(Err(error)) => eprintln!("helm-dev: render failed: {error}"),
                    Err(error) => eprintln!("helm-dev: window gone: {error}"),
                }
            }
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
