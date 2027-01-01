//! Remote access: paired phones follow and drive this Helm's threads.
//!
//! The network side is `helm-remote`, on threads of its own. This side holds
//! who is paired and who is connected, passes what phones ask for to the
//! [`Workspace`], and keeps each phone up to date: any change in the
//! workspace wakes the phone's own task, which works out what's new since
//! what it sent last. Nothing is queued per change, so a slow phone only
//! ever gets the latest state.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::*;
use helm_core::ThreadId;
use helm_remote::crypto::{Secret, SigningKeys};
use helm_remote::host::{
    Answer, CODE_LIFETIME, Call, Host, HostConfig, HostEvent, LinkId, PairedDevice,
};
use helm_remote::net::{Relay, relay_url};
use helm_remote::sync::snapshot;
use helm_remote_proto::{
    Bytes, Cursor, ErrorCode, HostInfo, Overview, Push, RemoteError, Request, Response, ThreadInfo,
    ThreadState,
};
use helm_store::{RemoteAuditRecord, RemoteDeviceRecord, now_ms};
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::secrets;
use crate::workspace::{Workspace, remote::thread_state};

/// The setting that turns remote access on ("on").
const ACCESS_KEY: &str = "remote.access";
/// The setting for the relay: "public", "off", or a relay's address.
const RELAY_KEY: &str = "remote.relay";
/// The setting that lets the computer sleep while remote access is on
/// ("off").
const KEEP_AWAKE_KEY: &str = "remote.keep-awake";

/// How long changes are gathered before a phone hears of them.
const GATHER: Duration = Duration::from_millis(80);
/// Threads one phone can follow at once.
const MAX_FOLLOWED: usize = 16;
/// The most items a phone gets of a thread at once.
const MAX_ITEMS: u32 = 5000;
/// How long the human has to answer a phone that wants to pair.
const PAIR_ANSWER: Duration = Duration::from_secs(2 * 60);
/// A thread's last activity has to move this much to be news by itself.
const ACTIVITY_STEP: i64 = 30_000;

/// Finds remote access from anywhere in the app.
struct RemoteGlobal(Entity<Remote>);

impl Global for RemoteGlobal {}

pub fn remote(cx: &App) -> Option<Entity<Remote>> {
    cx.try_global::<RemoteGlobal>()
        .map(|global| global.0.clone())
}

/// Whether it's on (or trying to be), so Helm should keep running.
fn is_on(cx: &App) -> bool {
    remote(cx).is_some_and(|remote| remote.read(cx).access.is_up())
}

pub fn init(window: AnyWindowHandle, workspace: &Entity<Workspace>, cx: &mut App) {
    let remote = cx.new(|cx| Remote::new(window, workspace, cx));
    cx.set_global(RemoteGlobal(remote.clone()));
    workspace.update(cx, |_, cx| {
        // The sidebar shows who's connected.
        cx.observe(&remote, |_, _, cx| cx.notify()).detach();
    });
    let _ = window.update(cx, |_, window, cx| {
        // Closing the window would quit Helm and leave the phone with
        // nothing: it only goes out of sight.
        window.on_window_should_close(cx, |window, cx| {
            if !is_on(cx) {
                return true;
            }
            if cfg!(target_os = "macos") {
                cx.hide();
            } else {
                window.minimize_window();
            }
            false
        });
    });
}

/// Quits Helm, after asking when phones rely on it.
pub fn quit(cx: &mut App) {
    let window = remote(cx).map(|remote| remote.read(cx).window);
    let Some(window) = window.filter(|_| is_on(cx)) else {
        cx.quit();
        return;
    };
    let answer = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Warning,
            "Quit Helm?",
            Some(
                "Remote access is on. Quitting stops the agents that are running, and your \
                 phone can't reach this computer until you open Helm again.",
            ),
            &["Quit", "Cancel"],
            cx,
        )
    });
    let Ok(answer) = answer else {
        cx.quit();
        return;
    };
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Off,
    Starting,
    On,
    Failed(String),
}

impl Access {
    /// It's on, or about to be. One that failed isn't.
    fn is_up(&self) -> bool {
        matches!(self, Access::Starting | Access::On)
    }
}

/// Where pairing a phone is.
pub enum Pairing {
    Idle,
    /// The phone should scan this.
    Code {
        text: SharedString,
        /// `None` when it doesn't fit in one.
        qr: Option<Qr>,
    },
    /// A phone used the code: is it the human's?
    Asking {
        name: SharedString,
        digits: SharedString,
        answer: Answer<bool>,
    },
    /// What came of it.
    Ended(SharedString),
}

/// A connected phone.
struct Link {
    /// Its endpoint id, as in its [`RemoteDeviceRecord`].
    device: String,
    /// `None` until it's known.
    relayed: Option<bool>,
    /// Tells its task that something may have changed.
    wake: async_channel::Sender<()>,
    /// It wants the lists.
    lists: bool,
    /// The lists as it has them.
    sent: Option<Overview>,
    followed: HashMap<ThreadId, Followed>,
    _task: Task<()>,
}

/// A thread a phone follows.
struct Followed {
    /// What it has; `None` to start with the transcript.
    cursor: Option<Cursor>,
    limit: usize,
    sent: Option<ThreadState>,
}

pub struct Remote {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    pub access: Access,
    pub relay: Relay,
    pub keep_awake: bool,
    pub devices: Vec<RemoteDeviceRecord>,
    pub pairing: Pairing,
    host: Option<Host>,
    links: HashMap<LinkId, Link>,
    activity: Option<Activity>,
    _run: Option<Task<()>>,
    _pairing: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    /// Where a development run leaves its pairing code (see dev.rs).
    #[cfg(feature = "dev-tools")]
    dev_code: Option<std::path::PathBuf>,
    /// Whether a development run still asks before pairing.
    #[cfg(feature = "dev-tools")]
    dev_asks: bool,
}

impl Remote {
    fn new(window: AnyWindowHandle, workspace: &Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx);
        let devices = match state.store().map(|store| store.load_remote_devices()) {
            Some(Ok(devices)) => devices,
            Some(Err(error)) => {
                tracing::error!(%error, "couldn't load the paired phones");
                Vec::new()
            }
            None => Vec::new(),
        };
        let on = state.setting(ACCESS_KEY).as_deref() == Some("on");
        let relay = relay_from(state.setting(RELAY_KEY).as_deref());
        let keep_awake = state.setting(KEEP_AWAKE_KEY).as_deref() != Some("off");
        let subscriptions = vec![
            cx.observe(workspace, |this, _, _| this.wake_all()),
            cx.on_app_quit(|this, cx| {
                // Phones hear that Helm is going, instead of finding out.
                let wait = this
                    .host
                    .take()
                    .map(|_| cx.background_executor().timer(Duration::from_millis(80)));
                async move {
                    if let Some(wait) = wait {
                        wait.await;
                    }
                }
            }),
        ];
        let mut remote = Self {
            window,
            workspace: workspace.downgrade(),
            access: Access::Off,
            relay,
            keep_awake,
            devices,
            pairing: Pairing::Idle,
            host: None,
            links: HashMap::new(),
            activity: None,
            _run: None,
            _pairing: None,
            _subscriptions: subscriptions,
            #[cfg(feature = "dev-tools")]
            dev_code: None,
            #[cfg(feature = "dev-tools")]
            dev_asks: false,
        };
        if on {
            remote.start(cx);
        }
        remote
    }

    pub fn set_on(&mut self, on: bool, cx: &mut Context<Self>) {
        AppState::global(cx).save_setting(ACCESS_KEY, if on { "on" } else { "off" });
        self.stop(cx);
        if on {
            self.start(cx);
        }
    }

    /// Changes how phones reach this computer.
    pub fn set_relay(&mut self, relay: Relay, cx: &mut Context<Self>) -> Result<(), String> {
        let value = match &relay {
            Relay::Public => "public",
            Relay::Off => "off",
            Relay::Own(url) => {
                relay_url(url).map_err(|error| error.to_string())?;
                url.trim()
            }
        };
        AppState::global(cx).save_setting(RELAY_KEY, value);
        if self.relay != relay {
            self.relay = relay;
            if self.access != Access::Off {
                self.stop(cx);
                self.start(cx);
            }
        }
        cx.notify();
        Ok(())
    }

    pub fn set_keep_awake(&mut self, on: bool, cx: &mut Context<Self>) {
        self.keep_awake = on;
        AppState::global(cx).save_setting(KEEP_AWAKE_KEY, if on { "on" } else { "off" });
        self.activity = self.access.is_up().then(|| Activity::begin(on));
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.access = Access::Starting;
        self.activity = Some(Activity::begin(self.keep_awake));
        let records = self.devices.clone();
        self._run = Some(cx.spawn(async move |this, cx| {
            // The credential store may ask the human first.
            let ready = cx
                .background_executor()
                .spawn(async move {
                    let keys = Keys::load_or_create()?;
                    let secret = keys.endpoint()?;
                    Ok::<_, String>((secret, paired(&keys, records), computer_name()))
                })
                .await;
            let events = this.update(cx, |this, cx| {
                cx.notify();
                match ready {
                    Ok((secret, mut devices, name)) => {
                        still_paired(&mut devices, &this.devices);
                        let (host, events) = Host::start(HostConfig {
                            secret,
                            relay: this.relay.clone(),
                            info: HostInfo {
                                name,
                                helm_version: env!("CARGO_PKG_VERSION").into(),
                            },
                            devices,
                        });
                        this.host = Some(host);
                        Some(events)
                    }
                    Err(error) => {
                        this.failed(error);
                        None
                    }
                }
            });
            let Ok(Some(events)) = events else { return };
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.handle(event, cx)).is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.access = Access::Off;
        self._run = None;
        self.host = None;
        self.links.clear();
        self.activity = None;
        self._pairing = None;
        self.pairing = Pairing::Idle;
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| workspace.drop_feeds(cx));
        }
        cx.notify();
    }

    fn failed(&mut self, error: String) {
        tracing::error!(%error, "remote access failed");
        self.access = Access::Failed(error);
        self.host = None;
        self.links.clear();
        self.activity = None;
        self.pairing = Pairing::Idle;
    }

    /// Whether this phone is connected, and if so whether its traffic goes
    /// through a relay (`None` until it's known).
    pub fn connection(&self, device: &str) -> Option<Option<bool>> {
        self.links
            .values()
            .find(|link| link.device == device)
            .map(|link| link.relayed)
    }

    /// The names of the connected phones.
    pub fn connected(&self) -> Vec<String> {
        self.devices
            .iter()
            .filter(|device| self.connection(&device.id).is_some())
            .map(|device| device.name.clone())
            .collect()
    }

    fn device_name(&self, id: &str) -> String {
        self.devices
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "a phone".into())
    }

    fn wake_all(&self) {
        for link in self.links.values() {
            let _ = link.wake.try_send(());
        }
    }

    fn handle(&mut self, event: HostEvent, cx: &mut Context<Self>) {
        match event {
            HostEvent::Started => {
                self.access = Access::On;
                #[cfg(feature = "dev-tools")]
                if self.dev_code.is_some() {
                    self.start_pairing(cx);
                }
            }
            HostEvent::Failed(error) => self.failed(error),
            HostEvent::PairRequest {
                name,
                digits,
                answer,
            } => self.pair_request(name, digits, answer, cx),
            HostEvent::Paired { device, saved } => self.save_device(device, saved, cx),
            HostEvent::Connected {
                link,
                device,
                pushes,
            } => {
                let device = Bytes::from(device).hex();
                self.seen(&device, cx);
                let (wake, woken) = async_channel::bounded(1);
                self.links.insert(
                    link,
                    Link {
                        device,
                        relayed: None,
                        wake,
                        lists: false,
                        sent: None,
                        followed: HashMap::new(),
                        _task: keep_up(link, woken, pushes, cx),
                    },
                );
            }
            HostEvent::Path { link, relayed } => {
                if let Some(link) = self.links.get_mut(&link) {
                    link.relayed = Some(relayed);
                }
            }
            HostEvent::Asked { link, call, answer } => return self.asked(link, call, answer, cx),
            HostEvent::Disconnected { link } => {
                if let Some(link) = self.links.remove(&link) {
                    self.seen(&link.device, cx);
                }
            }
        }
        cx.notify();
    }

    fn seen(&mut self, device: &str, cx: &App) {
        let now = now_ms();
        if let Some(found) = self.devices.iter_mut().find(|found| found.id == device) {
            found.last_seen = Some(now);
        }
        if let Some(store) = AppState::global(cx).store() {
            store.remote_device_seen(device, now);
        }
    }

    // Pairing

    /// Shows a new pairing code.
    pub fn start_pairing(&mut self, cx: &mut Context<Self>) {
        let Some(host) = &self.host else { return };
        let ticket = host.show_code();
        self._pairing = Some(cx.spawn(async move |this, cx| {
            let Ok(ticket) = ticket.await else { return };
            let shown = this.update(cx, |this, cx| {
                let text = ticket.encode();
                #[cfg(feature = "dev-tools")]
                if let Some(path) = &this.dev_code
                    && let Err(error) = std::fs::write(path, &text)
                {
                    tracing::error!(%error, "couldn't write the pairing code");
                }
                this.pairing = Pairing::Code {
                    qr: Qr::new(&text),
                    text: text.into(),
                };
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            cx.background_executor().timer(CODE_LIFETIME).await;
            let _ = this.update(cx, |this, cx| {
                this.pairing = Pairing::Ended("The code ran out. Show a new one.".into());
                cx.notify();
            });
        }));
    }

    /// Takes the code away, and says no to a phone that used it.
    pub fn stop_pairing(&mut self, cx: &mut Context<Self>) {
        if let Some(host) = &self.host {
            host.hide_code();
        }
        self._pairing = None;
        // Dropping the question answers it with no.
        self.pairing = Pairing::Idle;
        cx.notify();
    }

    fn pair_request(
        &mut self,
        name: String,
        digits: String,
        answer: Answer<bool>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "dev-tools")]
        if self.dev_code.is_some() && !self.dev_asks {
            answer.send(true);
            return;
        }
        self.pairing = Pairing::Asking {
            name: name.into(),
            digits: digits.into(),
            answer,
        };
        self._pairing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAIR_ANSWER).await;
            let _ = this.update(cx, |this, cx| {
                this.pairing = Pairing::Ended("The phone stopped waiting.".into());
                cx.notify();
            });
        }));
        // The human is looking at their phone: bring the question to them.
        cx.activate(true);
    }

    /// The human's answer to a phone that wants to pair.
    pub fn answer_pairing(&mut self, yes: bool, cx: &mut Context<Self>) {
        let Pairing::Asking { name, answer, .. } =
            std::mem::replace(&mut self.pairing, Pairing::Idle)
        else {
            return;
        };
        self._pairing = None;
        let waited = answer.send(yes);
        self.pairing = Pairing::Ended(match (yes, waited) {
            (false, _) => format!("“{name}” wasn't paired.").into(),
            (true, false) => "The phone stopped waiting. Show a new code.".into(),
            (true, true) => format!("Pairing “{name}”…").into(),
        });
        cx.notify();
    }

    /// Keeps a phone the human said yes to: its key in the credential store,
    /// the rest in Helm's database.
    fn save_device(&mut self, device: PairedDevice, saved: Answer<bool>, cx: &mut Context<Self>) {
        let record = RemoteDeviceRecord {
            id: Bytes::from(device.id).hex(),
            name: device.name,
            p256: device.signing.p256().to_vec(),
            mldsa: device.signing.mldsa().to_vec(),
            paired_at: now_ms(),
            last_seen: None,
        };
        let id = record.id.clone();
        let kept = cx.background_executor().spawn(async move {
            Keys::edit(|keys| {
                keys.devices.insert(id, Bytes::from(*device.key.bytes()));
            })
        });
        cx.spawn(async move |this, cx| {
            let kept = kept.await;
            let _ = this.update(cx, |this, cx| {
                let Some(store) = AppState::global(cx).store().cloned() else {
                    this.pairing = Pairing::Ended("Helm has nowhere to keep the phone.".into());
                    return;
                };
                match kept {
                    Ok(()) => {
                        this.devices.retain(|known| known.id != record.id);
                        store.save_remote_device(record.clone());
                        this.audit(&record.id, &record.name, false, "Pair", "done", cx);
                        this.pairing = Pairing::Ended(format!("Paired “{}”.", record.name).into());
                        this.devices.push(record);
                        saved.send(true);
                    }
                    Err(error) => {
                        tracing::error!(%error, "couldn't keep a phone's key");
                        this.pairing = Pairing::Ended(format!("Not paired: {error}").into());
                    }
                }
                cx.notify();
                #[cfg(feature = "dev-tools")]
                if this.dev_code.is_some() {
                    this.start_pairing(cx);
                }
            });
        })
        .detach();
    }

    /// Unpairs a phone and ends its connection.
    pub fn remove_device(&mut self, id: &str, cx: &mut Context<Self>) {
        let name = self.device_name(id);
        self.devices.retain(|device| device.id != id);
        self.links.retain(|_, link| link.device != id);
        if let Some(host) = &self.host
            && let Some(id) = Bytes::from_hex(id).and_then(|id| id.array())
        {
            host.remove(id);
        }
        if let Some(store) = AppState::global(cx).store() {
            store.delete_remote_device(id);
        }
        self.audit(id, &name, false, "Unpair", "done", cx);
        let id = id.to_string();
        cx.background_executor()
            .spawn(async move {
                let removed = Keys::edit(|keys| {
                    keys.devices.remove(&id);
                });
                if let Err(error) = removed {
                    tracing::error!(%error, "couldn't remove a phone's key");
                }
            })
            .detach();
        cx.notify();
    }

    // What phones ask for

    fn asked(
        &mut self,
        id: LinkId,
        call: Call,
        answer: Answer<Result<Response, RemoteError>>,
        cx: &mut Context<Self>,
    ) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        let device = link.device.clone();
        let (signed, what) = match &call {
            Call::Request(request) => (false, request.describe().map(str::to_string)),
            Call::Action(action) => (true, Some(action.describe())),
        };
        let reply = match call {
            Call::Request(Request::Overview) => {
                link.lists = true;
                link.sent = None;
                let _ = link.wake.try_send(());
                Task::ready(Ok(Response::Done))
            }
            Call::Request(Request::Subscribe {
                thread,
                cursor,
                limit,
            }) => {
                let known = self.workspace.upgrade().is_some_and(|workspace| {
                    workspace.read(cx).remote_thread(thread, cx).is_some()
                });
                Task::ready(if !known {
                    Err(RemoteError::gone("That thread"))
                } else if link.followed.len() >= MAX_FOLLOWED
                    && !link.followed.contains_key(&thread)
                {
                    Err(RemoteError::new(
                        ErrorCode::NotAllowed,
                        "Too many threads are open at once.",
                    ))
                } else {
                    link.followed.insert(
                        thread,
                        Followed {
                            cursor,
                            limit: limit.clamp(1, MAX_ITEMS) as usize,
                            sent: None,
                        },
                    );
                    let _ = link.wake.try_send(());
                    Ok(Response::Done)
                })
            }
            Call::Request(Request::Unsubscribe { thread }) => {
                link.followed.remove(&thread);
                Task::ready(Ok(Response::Done))
            }
            call => {
                let (name, workspace) = (self.device_name(&device), self.workspace.clone());
                self.window
                    .update(cx, |_, window, cx| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.remote_call(call, &name, window, cx)
                        })
                    })
                    .and_then(|task| task)
                    .unwrap_or_else(|_| {
                        Task::ready(Err(RemoteError::failed("Helm's window is closed.")))
                    })
            }
        };
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            if let Some(what) = what {
                let _ = this.update(cx, |this, cx| {
                    let outcome = match &result {
                        Ok(_) => "done",
                        Err(error) => &error.message,
                    };
                    let name = this.device_name(&device);
                    this.audit(&device, &name, signed, &what, outcome, cx);
                });
            }
            answer.send(result);
        })
        .detach();
    }

    fn audit(&self, id: &str, name: &str, signed: bool, action: &str, outcome: &str, cx: &App) {
        tracing::info!(device = name, signed, action, outcome, "remote access");
        if let Some(store) = AppState::global(cx).store() {
            store.add_remote_audit(RemoteAuditRecord {
                at: now_ms(),
                device_id: id.into(),
                device_name: name.into(),
                signed,
                action: action.into(),
                outcome: outcome.into(),
            });
        }
    }

    // Keeping phones up to date

    /// What this phone doesn't have yet.
    fn next_pushes(&mut self, id: LinkId, cx: &mut Context<Self>) -> Vec<Push> {
        let (Some(link), Some(workspace)) = (self.links.get_mut(&id), self.workspace.upgrade())
        else {
            return Vec::new();
        };
        let mut pushes = Vec::new();
        if link.lists {
            let now = workspace.read(cx).remote_overview(cx);
            pushes.extend(list_changes(&mut link.sent, now));
        }
        link.followed.retain(|thread, followed| {
            let Some(thread) = workspace.read(cx).remote_thread(*thread, cx) else {
                return false;
            };
            thread.update(cx, |thread, cx| {
                if !thread.is_loaded() {
                    // Loading it wakes this phone again.
                    thread.ensure_loaded(cx);
                    return;
                }
                let end = thread.feed().cursor();
                let missed = followed
                    .cursor
                    .and_then(|from| Some((from, thread.feed().since(from)?)));
                match missed {
                    Some((from, (events, next))) if next != from.index => {
                        followed.cursor = Some(Cursor {
                            index: next,
                            ..from
                        });
                        pushes.push(Push::Events {
                            thread: thread.id,
                            from,
                            next,
                            events,
                        });
                    }
                    Some(_) => {}
                    None => {
                        followed.cursor = Some(end);
                        pushes.extend(snapshot(thread.id, &thread.transcript, end, followed.limit));
                    }
                }
                // After the events, so a request's tool call is there first.
                let state = thread_state(thread, cx);
                if followed.cursor == Some(end)
                    && !followed
                        .sent
                        .as_ref()
                        .is_some_and(|sent| same_state(sent, &state))
                {
                    pushes.push(Push::ThreadState {
                        thread: thread.id,
                        state: state.clone(),
                    });
                    followed.sent = Some(state);
                }
            });
            true
        });
        pushes
    }

    /// Turns remote access on for a development run (see dev.rs).
    #[cfg(feature = "dev-tools")]
    pub fn dev_start(
        &mut self,
        code: std::path::PathBuf,
        relay: Relay,
        asks: bool,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        self.dev_code = Some(code);
        self.dev_asks = asks;
        self.relay = relay;
        self.start(cx);
    }
}

/// Drops phones that were removed while their keys were being read: there was
/// no host yet to tell.
fn still_paired(devices: &mut Vec<PairedDevice>, records: &[RemoteDeviceRecord]) {
    devices.retain(|device| {
        let id = Bytes::from(device.id).hex();
        records.iter().any(|record| record.id == id)
    });
}

/// A phone's own task: sends it what's new whenever something may be, no
/// faster than the network takes it.
fn keep_up(
    link: LinkId,
    woken: async_channel::Receiver<()>,
    pushes: async_channel::Sender<Push>,
    cx: &mut Context<Remote>,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while woken.recv().await.is_ok() {
            cx.background_executor().timer(GATHER).await;
            let _ = woken.try_recv();
            loop {
                let next = this.update(cx, |this, cx| this.next_pushes(link, cx));
                match next {
                    Ok(next) if next.is_empty() => break,
                    Ok(next) => {
                        for push in next {
                            if pushes.send(push).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(_) => return,
                }
            }
        }
    })
}

/// Whether nothing worth sending changed. Activity by itself isn't, until it
/// adds up.
fn same_thread(a: &ThreadInfo, b: &ThreadInfo) -> bool {
    (a.updated_at - b.updated_at).abs() < ACTIVITY_STEP
        && *a
            == ThreadInfo {
                updated_at: a.updated_at,
                ..b.clone()
            }
}

fn same_state(a: &ThreadState, b: &ThreadState) -> bool {
    same_thread(&a.info, &b.info)
        && *a
            == ThreadState {
                info: a.info.clone(),
                ..b.clone()
            }
}

/// The pushes that turn the lists a phone has into `now`, which `sent` then
/// says it has.
fn list_changes(sent: &mut Option<Overview>, now: Overview) -> Vec<Push> {
    let same_rows = |sent: &Overview| {
        sent.projects == now.projects
            && sent.swarms == now.swarms
            && sent.boards == now.boards
            && sent.delegate == now.delegate
            && sent.threads.len() == now.threads.len()
            && sent
                .threads
                .iter()
                .zip(&now.threads)
                .all(|(a, b)| a.id == b.id)
    };
    let Some(had) = sent.as_mut().filter(|sent| same_rows(sent)) else {
        *sent = Some(now.clone());
        return vec![Push::Overview { overview: now }];
    };
    let mut pushes = Vec::new();
    let mut threads = Vec::new();
    for (had, now) in had.threads.iter_mut().zip(now.threads) {
        if !same_thread(had, &now) {
            threads.push(now.clone());
            *had = now;
        }
    }
    if !threads.is_empty() {
        pushes.push(Push::Threads { threads });
    }
    if had.waiting != now.waiting {
        had.waiting = now.waiting.clone();
        pushes.push(Push::Waiting { items: now.waiting });
    }
    pushes
}

fn relay_from(setting: Option<&str>) -> Relay {
    match setting {
        None | Some("public") => Relay::Public,
        Some("off") => Relay::Off,
        Some(url) => Relay::Own(url.to_string()),
    }
}

/// The keys remote access uses, as the credential store holds them.
#[derive(Serialize, Deserialize)]
struct Keys {
    /// This computer's endpoint.
    endpoint: Bytes,
    /// The key shared with each phone, by its endpoint id.
    #[serde(default)]
    devices: BTreeMap<String, Bytes>,
}

/// Held while the keys are read and written back.
static KEYS: Mutex<()> = Mutex::new(());

impl Keys {
    fn load() -> Result<Option<Self>, String> {
        let Some(text) = secrets::load_remote_keys()? else {
            return Ok(None);
        };
        // Not replaced when they don't read: that would unpair every phone.
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| "the saved keys for remote access are damaged".into())
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string(self).map_err(|error| error.to_string())?;
        secrets::save_remote_keys(&text)
    }

    /// Blocking: the credential store may ask the human.
    fn load_or_create() -> Result<Self, String> {
        let _held = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = Self::load()? {
            return Ok(keys);
        }
        let keys = Self {
            endpoint: Bytes::from(*Secret::random().bytes()),
            devices: BTreeMap::new(),
        };
        keys.save()?;
        Ok(keys)
    }

    /// Blocking, too.
    fn edit(edit: impl FnOnce(&mut Self)) -> Result<(), String> {
        let _held = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut keys) = Self::load()? else {
            return Err("the keys for remote access are gone".into());
        };
        edit(&mut keys);
        keys.save()
    }

    fn endpoint(&self) -> Result<Secret, String> {
        self.endpoint
            .array()
            .map(Secret::new)
            .ok_or_else(|| "the saved keys for remote access are damaged".into())
    }
}

/// The phones that can connect: those whose key is there.
fn paired(keys: &Keys, records: Vec<RemoteDeviceRecord>) -> Vec<PairedDevice> {
    records
        .into_iter()
        .filter_map(|record| {
            let device = (|| {
                Some(PairedDevice {
                    id: Bytes::from_hex(&record.id)?.array()?,
                    key: Secret::new(keys.devices.get(&record.id)?.array()?),
                    signing: SigningKeys::new(&record.p256, &record.mldsa)?,
                    name: record.name.clone(),
                })
            })();
            if device.is_none() {
                tracing::warn!(device = %record.name, "a phone's key is gone; pair it again");
            }
            device
        })
        .collect()
}

/// What this computer goes by.
fn computer_name() -> String {
    let ask = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        let name = String::from_utf8(output.stdout).ok()?.trim().to_string();
        (output.status.success() && !name.is_empty()).then_some(name)
    };
    let name = if cfg!(target_os = "macos") {
        ask("/usr/sbin/scutil", &["--get", "ComputerName"])
    } else {
        ask("hostname", &[])
    };
    name.unwrap_or_else(|| "My computer".into())
}

/// A QR code, as runs of dark squares.
#[derive(Clone)]
pub struct Qr {
    /// Squares to a side.
    pub width: usize,
    /// Row, first column, and how many.
    pub runs: Vec<(usize, usize, usize)>,
}

impl Qr {
    fn new(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
            .ok()?;
        let width = code.width();
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        for (index, color) in code.to_colors().into_iter().enumerate() {
            let (row, column) = (index / width, index % width);
            if color != qrcode::Color::Dark {
                continue;
            }
            match runs.last_mut() {
                Some((last, start, length)) if *last == row && *start + *length == column => {
                    *length += 1;
                }
                _ => runs.push((row, column, 1)),
            }
        }
        Some(Self { width, runs })
    }
}

/// While it's held, macOS lets Helm work at full speed out of sight, and
/// (with `keep_awake`) doesn't put the computer to sleep by itself.
#[cfg(target_os = "macos")]
struct Activity(
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
);

#[cfg(target_os = "macos")]
impl Activity {
    fn begin(keep_awake: bool) -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        let options = if keep_awake {
            NSActivityOptions::UserInitiated
        } else {
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
        };
        let reason = NSString::from_str("Helm's remote access is on");
        Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: this is the activity `beginActivityWithOptions` returned.
        unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&self.0) }
    }
}

#[cfg(not(target_os = "macos"))]
struct Activity;

#[cfg(not(target_os = "macos"))]
impl Activity {
    fn begin(_keep_awake: bool) -> Self {
        Self
    }
}

#[cfg(test)]
mod tests {
    use helm_core::{ProjectId, ThreadId, ThreadStatus};
    use helm_remote::net::Relay;
    use helm_remote_proto::{Overview, Push, ThreadInfo, WaitingItem};

    use super::{
        ACTIVITY_STEP, Bytes, PairedDevice, Qr, RemoteDeviceRecord, Secret, list_changes,
        relay_from, still_paired,
    };

    fn thread(title: &str) -> ThreadInfo {
        ThreadInfo {
            id: ThreadId::new(),
            project: ProjectId::new(),
            title: title.into(),
            harness: "claude".into(),
            harness_name: "Claude".into(),
            status: ThreadStatus::Idle,
            doing: None,
            turn_since: None,
            unread: false,
            updated_at: 1_000_000,
            swarm: None,
            issue: None,
        }
    }

    #[test]
    fn a_phone_removed_while_starting_stays_out() {
        let signing = helm_remote::crypto::software::SoftwareKeys::generate().public();
        let device = |id: u8| PairedDevice {
            id: [id; 32],
            key: Secret::new([0; 32]),
            signing: signing.clone(),
            name: "iPhone".into(),
        };
        let record = RemoteDeviceRecord {
            id: Bytes::from([1; 32]).hex(),
            name: "iPhone".into(),
            p256: signing.p256().to_vec(),
            mldsa: signing.mldsa().to_vec(),
            paired_at: 0,
            last_seen: None,
        };
        let mut devices = vec![device(1), device(2)];
        still_paired(&mut devices, &[record]);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, [1; 32]);
    }

    #[test]
    fn a_phone_hears_only_what_changed() {
        let mut now = Overview {
            threads: vec![thread("a"), thread("b")],
            ..Overview::default()
        };
        let mut sent = None;
        assert!(matches!(
            list_changes(&mut sent, now.clone())[..],
            [Push::Overview { .. }]
        ));
        assert!(list_changes(&mut sent, now.clone()).is_empty());

        now.threads[1].status = ThreadStatus::Running;
        now.waiting.push(WaitingItem::SignIn {
            thread: now.threads[0].id,
            title: "a".into(),
            harness: "Claude".into(),
        });
        let pushes = list_changes(&mut sent, now.clone());
        let [Push::Threads { threads }, Push::Waiting { items }] = &pushes[..] else {
            panic!("{pushes:?}");
        };
        assert_eq!(threads, &now.threads[1..]);
        assert_eq!(items.len(), 1);
        assert_eq!(sent.as_ref(), Some(&now));

        // A thread came: the order of all of them matters.
        now.threads.insert(0, thread("c"));
        assert!(matches!(
            list_changes(&mut sent, now)[..],
            [Push::Overview { .. }]
        ));
    }

    #[test]
    fn activity_is_news_once_it_adds_up() {
        let mut now = Overview {
            threads: vec![thread("a")],
            ..Overview::default()
        };
        let mut sent = None;
        list_changes(&mut sent, now.clone());
        // Small steps don't move what the phone is taken to have.
        for _ in 0..3 {
            now.threads[0].updated_at += ACTIVITY_STEP / 4;
            assert!(list_changes(&mut sent, now.clone()).is_empty());
        }
        now.threads[0].updated_at += ACTIVITY_STEP / 4;
        assert_eq!(list_changes(&mut sent, now).len(), 1);
    }

    #[test]
    fn the_relay_setting_reads_back() {
        assert_eq!(relay_from(None), Relay::Public);
        assert_eq!(relay_from(Some("public")), Relay::Public);
        assert_eq!(relay_from(Some("off")), Relay::Off);
        assert_eq!(
            relay_from(Some("https://relay.example.com")),
            Relay::Own("https://relay.example.com".into())
        );
    }

    #[test]
    fn a_pairing_code_fits_a_qr_code() {
        let text = format!("HELM1-{}", "A2".repeat(200));
        let qr = Qr::new(&text).unwrap();
        assert!(qr.width <= 97, "{}", qr.width);
        // The finder pattern's first row: seven dark squares.
        assert_eq!(qr.runs[0], (0, 0, 7));
    }
}
