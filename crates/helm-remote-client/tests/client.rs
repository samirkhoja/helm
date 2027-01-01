//! The phone's core against a real host in this process, without relays.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use helm_core::{ProjectId, ThreadEvent, ThreadId, ThreadStatus, Transcript, TurnOrigin};
use helm_remote::crypto::Secret;
use helm_remote::crypto::software::SoftwareKeys;
use helm_remote::host::{Call, Host, HostConfig, HostEvent};
use helm_remote::net::Relay;
use helm_remote::sync::{Feed, snapshot};
use helm_remote_client::*;
use helm_remote_proto::{
    Action, Cursor, HostInfo, Overview, ProjectInfo, Push, Request, Response, ThreadInfo, Ticket,
};

/// A computer with one project and one thread.
struct Mac {
    host: Host,
    world: Arc<Mutex<World>>,
}

struct World {
    project: ProjectId,
    thread: ThreadId,
    transcript: Transcript,
    feed: Feed,
    pushes: Option<async_channel::Sender<Push>>,
    /// Where the phone is in the thread, while it follows it.
    at: Option<Cursor>,
    calls: Vec<Call>,
    device: Option<[u8; 32]>,
    connections: usize,
}

impl World {
    fn overview(&self) -> Overview {
        Overview {
            projects: vec![ProjectInfo {
                id: self.project,
                name: "demo".into(),
                path: "~/demo".into(),
            }],
            threads: vec![ThreadInfo {
                id: self.thread,
                project: self.project,
                title: "Fix it".into(),
                harness: "fake".into(),
                harness_name: "Fake".into(),
                status: ThreadStatus::Idle,
                doing: None,
                turn_since: None,
                unread: false,
                updated_at: 1,
                swarm: None,
                issue: None,
            }],
            ..Overview::default()
        }
    }

    fn push(&self, push: Push) {
        if let Some(pushes) = &self.pushes {
            let _ = pushes.try_send(push);
        }
    }

    /// Sends the phone what it doesn't have of the thread.
    fn catch_up(&mut self) {
        let Some(from) = self.at else { return };
        match self.feed.since(from) {
            Some((events, next)) if next != from.index => {
                self.at = Some(Cursor {
                    index: next,
                    ..from
                });
                self.push(Push::Events {
                    thread: self.thread,
                    from,
                    next,
                    events,
                });
            }
            Some(_) => {}
            None => {
                let end = self.feed.cursor();
                self.at = Some(end);
                for part in snapshot(self.thread, &self.transcript, end, 200) {
                    self.push(part);
                }
            }
        }
    }

    fn happens(&mut self, text: &str) {
        let event = ThreadEvent::UserPrompt {
            turn: 1,
            text: text.into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        };
        self.transcript.apply(&event);
        self.feed.push(&event);
        self.catch_up();
    }

    fn asked(&mut self, call: Call) -> Response {
        self.calls.push(call.clone());
        match call {
            Call::Request(Request::Overview) => self.push(Push::Overview {
                overview: self.overview(),
            }),
            Call::Request(Request::Subscribe { cursor, .. }) => {
                // An epoch that never was: start with the transcript.
                self.at = Some(cursor.unwrap_or(Cursor { epoch: 0, index: 0 }));
                self.catch_up();
            }
            _ => {}
        }
        Response::Done
    }
}

impl Mac {
    fn start() -> Self {
        let (host, events) = Host::start(HostConfig {
            secret: Secret::random(),
            relay: Relay::Off,
            info: HostInfo {
                name: "Test Mac".into(),
                helm_version: "0".into(),
            },
            devices: Vec::new(),
        });
        let world = Arc::new(Mutex::new(World {
            project: ProjectId::new(),
            thread: ThreadId::new(),
            transcript: Transcript::new(),
            feed: Feed::new(),
            pushes: None,
            at: None,
            calls: Vec::new(),
            device: None,
            connections: 0,
        }));
        let shared = world.clone();
        std::thread::spawn(move || {
            while let Ok(event) = events.recv_blocking() {
                let mut world = shared.lock().unwrap();
                match event {
                    HostEvent::PairRequest { answer, .. } => {
                        answer.send(true);
                    }
                    HostEvent::Paired { device, saved } => {
                        world.device = Some(device.id);
                        saved.send(true);
                    }
                    HostEvent::Connected { pushes, .. } => {
                        world.pushes = Some(pushes);
                        world.at = None;
                        world.connections += 1;
                    }
                    HostEvent::Asked { call, answer, .. } => {
                        answer.send(Ok(world.asked(call)));
                    }
                    HostEvent::Failed(error) => panic!("{error}"),
                    _ => {}
                }
            }
        });
        Self { host, world }
    }

    fn with<T>(&self, use_it: impl FnOnce(&mut World) -> T) -> T {
        use_it(&mut self.world.lock().unwrap())
    }

    fn thread(&self) -> String {
        self.with(|world| world.thread.to_string())
    }

    fn calls(&self, matching: impl Fn(&Call) -> bool) -> Vec<Call> {
        self.with(|world| {
            world
                .calls
                .iter()
                .filter(|call| matching(call))
                .cloned()
                .collect()
        })
    }
}

struct Keys {
    keys: SoftwareKeys,
    says_no: AtomicBool,
    reasons: Mutex<Vec<String>>,
}

impl Signer for Keys {
    fn sign(&self, message: Vec<u8>, reason: String) -> Result<Signatures, SignerError> {
        self.reasons.lock().unwrap().push(reason);
        if self.says_no.load(Ordering::Relaxed) {
            return Err(SignerError::Cancelled);
        }
        let (p256, mldsa) = self.keys.sign(&message);
        Ok(Signatures {
            p256: p256.0,
            mldsa: mldsa.0,
        })
    }
}

struct Listener {
    changes: Mutex<mpsc::Sender<Changed>>,
    /// Called once, when it hears that the phone is online.
    when_online: Mutex<Option<(Arc<HelmClient>, OnlineHook)>>,
}

type OnlineHook = Box<dyn FnOnce(&HelmClient) + Send>;

impl ClientListener for Listener {
    fn changed(&self, what: Changed) {
        if what == Changed::Link {
            let mut hook = self.when_online.lock().unwrap();
            let online = |(client, _): &mut (Arc<HelmClient>, _)| {
                matches!(client.link(), Link::Online { .. })
            };
            if let Some((client, hook)) = hook.take_if(online) {
                hook(&client);
            }
        }
        let _ = self.changes.lock().unwrap().send(what);
    }
}

struct Digits(Mutex<Option<String>>);

impl PairingListener for Digits {
    fn confirm(&self, digits: String) {
        *self.0.lock().unwrap() = Some(digits);
    }
}

struct Phone {
    client: Arc<HelmClient>,
    changed: mpsc::Receiver<Changed>,
    listener: Arc<Listener>,
    keys: Arc<Keys>,
}

/// Runs what Swift awaits.
fn wait_for<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(work)
}

impl Phone {
    fn paired_with(mac: &Mac) -> Self {
        let keys = Arc::new(Keys {
            keys: SoftwareKeys::generate(),
            says_no: AtomicBool::new(false),
            reasons: Mutex::default(),
        });
        let ticket: Ticket = mac.host.show_code().blocking_recv().unwrap();
        let identity = new_identity();
        let public = keys.keys.public();
        let digits = Arc::new(Digits(Mutex::new(None)));
        let computer = wait_for(pair(
            identity.clone(),
            ticket.encode().to_lowercase(),
            "Test phone".into(),
            public.p256().to_vec(),
            public.mldsa().to_vec(),
            digits.clone(),
        ))
        .unwrap();
        assert_eq!(computer.name, "Test Mac");
        assert!(digits.0.lock().unwrap().is_some());
        let (changes, changed) = mpsc::channel();
        let listener = Arc::new(Listener {
            changes: Mutex::new(changes),
            when_online: Mutex::new(None),
        });
        let client =
            HelmClient::new(identity, computer.record, keys.clone(), listener.clone()).unwrap();
        client.start();
        Self {
            client,
            changed,
            listener,
            keys,
        }
    }

    fn until(&self, what: &str, done: impl Fn(&HelmClient) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(&self.client) {
            let left = end.saturating_duration_since(Instant::now());
            assert!(
                self.changed.recv_timeout(left).is_ok(),
                "waited too long for {what}: {:?}",
                self.client.link()
            );
        }
    }

    fn online(&self) {
        self.until("the connection", |client| {
            matches!(client.link(), Link::Online { .. })
        });
    }
}

fn prompts(client: &HelmClient, thread: &str) -> Vec<(u32, String)> {
    client
        .entries(thread.into(), 0)
        .into_iter()
        .map(|entry| match entry.body {
            EntryBody::Prompt { text, .. } => (entry.index, text),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn is_subscribe(call: &Call) -> bool {
    matches!(call, Call::Request(Request::Subscribe { .. }))
}

#[test]
fn a_phone_follows_a_thread_and_catches_up_after_sleeping() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    let thread = mac.thread();
    phone.until("the lists", |client| !client.lists().threads.is_empty());
    assert_eq!(phone.client.lists().projects[0].path, "~/demo");

    mac.with(|world| world.happens("one"));
    phone.client.open_thread(thread.clone());
    phone.until("the transcript", |client| {
        client.entries(thread.clone(), 0).len() == 1
    });
    mac.with(|world| world.happens("two"));
    phone.until("the next event", |client| {
        prompts(client, &thread) == [(0, "one".into()), (1, "two".into())]
    });
    assert_eq!(phone.client.entries(thread.clone(), 1).len(), 1);

    phone.client.stop();
    phone.until("the end", |client| client.link() == Link::Stopped);
    // What it has stays readable, and what it misses comes later.
    assert_eq!(phone.client.entries(thread.clone(), 0).len(), 2);
    mac.with(|world| {
        world.pushes = None;
        world.happens("three");
    });
    phone.client.start();
    phone.until("what it missed", |client| {
        client.entries(thread.clone(), 0).len() == 3
    });
    let asked = mac.calls(is_subscribe);
    assert!(
        matches!(
            asked[..],
            [
                Call::Request(Request::Subscribe { cursor: None, .. }),
                Call::Request(Request::Subscribe {
                    cursor: Some(_),
                    ..
                })
            ]
        ),
        "only what's new is asked for: {asked:?}"
    );
}

#[test]
fn a_gap_is_asked_for_once() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    let thread = mac.thread();
    phone.online();
    phone.client.open_thread(thread.clone());
    phone.until("the transcript", |client| {
        client.thread(thread.clone()).unwrap().loaded
    });
    mac.with(|world| {
        // These go missing on the way; the ones after them don't fit.
        let pushes = world.pushes.take();
        world.happens("lost");
        world.pushes = pushes;
        for text in ["a", "b", "c"] {
            world.happens(text);
        }
    });
    phone.until("all of it", |client| {
        client.entries(thread.clone(), 0).len() == 4
    });
    std::thread::sleep(Duration::from_millis(200));
    // Once for the connection (a busy machine may lose one), and once more.
    let connections = mac.with(|world| world.connections);
    assert_eq!(mac.calls(is_subscribe).len(), connections + 1);
}

#[test]
fn a_thread_opened_as_the_connection_comes_up_is_asked_for_once() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    let thread = mac.thread();
    phone.client.stop();
    phone.until("the end", |client| client.link() == Link::Stopped);
    mac.with(|world| world.connections = 0);

    let opened = thread.clone();
    let open: OnlineHook = Box::new(move |client| client.open_thread(opened));
    *phone.listener.when_online.lock().unwrap() = Some((phone.client.clone(), open));
    phone.client.start();
    phone.until("the transcript", |client| {
        client.thread(thread.clone()).unwrap().loaded
    });
    std::thread::sleep(Duration::from_millis(200));
    let connections = mac.with(|world| world.connections);
    assert_eq!(mac.calls(is_subscribe).len(), connections);
}

#[test]
fn earlier_entries_come_when_asked_for() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    let thread = mac.thread();
    phone.online();
    mac.with(|world| {
        for index in 0..250 {
            world.happens(&index.to_string());
        }
    });
    phone.client.open_thread(thread.clone());
    phone.until("the latest", |client| {
        client.thread(thread.clone()).unwrap().loaded
    });
    let view = phone.client.thread(thread.clone()).unwrap();
    assert_eq!((view.earlier, view.end), (50, 250));
    // An entry's index is its place in the whole thread.
    assert_eq!(prompts(&phone.client, &thread)[0], (50, "50".into()));
    phone.client.show_earlier(thread.clone());
    phone.until("another transcript", |_| mac.calls(is_subscribe).len() == 2);
    assert!(matches!(
        mac.calls(is_subscribe)[1],
        Call::Request(Request::Subscribe {
            cursor: None,
            limit: 400,
            ..
        })
    ));
}

#[test]
fn allowing_takes_the_signer_and_chatting_does_not() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    let thread = mac.thread();
    let is_action = |call: &Call| matches!(call, Call::Action(_));
    wait_for(phone.client.send(thread.clone(), "hi".into())).unwrap();
    assert!(phone.keys.reasons.lock().unwrap().is_empty());

    let allow = || {
        wait_for(phone.client.allow(
            thread.clone(),
            7,
            1,
            "yes".into(),
            "Run cargo test".into(),
            Some("abc".into()),
        ))
    };
    phone.keys.says_no.store(true, Ordering::Relaxed);
    assert_eq!(allow(), Err(ClientError::Cancelled));
    assert!(mac.calls(is_action).is_empty());

    phone.keys.says_no.store(false, Ordering::Relaxed);
    allow().unwrap();
    assert!(matches!(
        &mac.calls(is_action)[..],
        [Call::Action(Action::AllowPermission { generation: 7, title, call: Some(call), .. })]
            if title == "Run cargo test" && call == "abc"
    ));
    assert_eq!(
        phone.keys.reasons.lock().unwrap()[..],
        ["Allow: Run cargo test", "Allow: Run cargo test"]
    );
}

#[test]
fn a_removed_phone_stops_trying() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    phone.online();
    mac.host.remove(mac.with(|world| world.device.unwrap()));
    phone.until("the refusal", |client| {
        matches!(client.link(), Link::Refused { .. })
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(mac.with(|world| world.connections), 1);
    // And says so at once, rather than waiting for a connection.
    let start = Instant::now();
    let error = wait_for(phone.client.send(mac.thread(), "hi".into())).unwrap_err();
    assert!(matches!(error, ClientError::Failed { .. }), "{error:?}");
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_message_sent_while_waking_up_waits_for_the_connection() {
    let mac = Mac::start();
    let phone = Phone::paired_with(&mac);
    phone.online();
    // Again and again, as when the app goes to the back and returns.
    for _ in 0..3 {
        phone.client.stop();
        phone.client.start();
        wait_for(phone.client.send(mac.thread(), "hi".into())).unwrap();
    }
    let sent = mac.calls(|call| matches!(call, Call::Request(Request::SendPrompt { .. })));
    assert_eq!(sent.len(), 3);
    phone.online();
}
