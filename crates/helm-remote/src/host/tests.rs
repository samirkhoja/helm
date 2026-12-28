//! A host and devices over real connections on this machine, without relays.

use std::sync::atomic::AtomicUsize;

use helm_core::{ProjectId, ThreadId};
use helm_remote_proto::{GitRoot, NewThread, Overview};

use super::*;
use crate::crypto::software::SoftwareKeys;
use crate::device::{self, DeviceError, PairedHost, Session};

/// How often a phone here tries to connect, and how long it waits in between.
const TRIES: usize = 10;
const AGAIN: Duration = Duration::from_millis(200);

/// A phone: its endpoint and signing keys.
struct Phone {
    endpoint: Endpoint,
    keys: SoftwareKeys,
}

impl Phone {
    async fn new() -> Self {
        Self {
            endpoint: net::bind(&Secret::random(), &Relay::Off, vec![])
                .await
                .unwrap(),
            keys: SoftwareKeys::generate(),
        }
    }

    fn id(&self) -> [u8; 32] {
        *self.endpoint.id().as_bytes()
    }

    fn info(&self) -> DeviceInfo {
        let public = self.keys.public();
        DeviceInfo {
            name: "Test\u{202e} phone\n".into(),
            p256: public.p256().into(),
            mldsa: public.mldsa().into(),
        }
    }

    /// Trying again is safe while the host can't be reached: the code isn't
    /// used up yet.
    async fn pair(&self, ticket: &Ticket) -> Result<PairedHost, DeviceError> {
        let mut tries = 1;
        loop {
            match device::pair(&self.endpoint, ticket, &self.info(), |_| {}).await {
                Err(DeviceError::Unreachable(_)) if tries < TRIES => tries += 1,
                result => return result,
            }
            tokio::time::sleep(AGAIN).await;
        }
    }

    /// Connects the way the app does: a connection that's lost is tried
    /// again, and only an answer from the host counts. A host says why it
    /// turns someone away in one packet, which a busy machine can lose, and
    /// one that restarted can still be refusing at its old address.
    async fn connect(&self, host: &PairedHost) -> Result<Session, DeviceError> {
        let mut tries = 1;
        loop {
            match device::connect(&self.endpoint, host).await {
                Err(DeviceError::Lost(_) | DeviceError::Unreachable(_)) if tries < TRIES => {
                    tries += 1
                }
                result => return result,
            }
            tokio::time::sleep(AGAIN).await;
        }
    }

    fn sign(&self, session: &Session, action: &Action) -> Signed {
        let action = serde_json::to_string(action).unwrap();
        let (counter, bytes) = session.to_sign(&action);
        let (p256, mldsa) = self.keys.sign(&bytes);
        Signed {
            action,
            counter,
            p256,
            mldsa,
        }
    }
}

/// The app's end of a host: it says yes to pairing (or not) and `Done` to
/// everything asked.
struct App {
    host: Host,
    agrees: Arc<std::sync::atomic::AtomicBool>,
    seen: Arc<Mutex<Vec<Call>>>,
    pairings: Arc<Mutex<Vec<(String, String)>>>,
    pushes: async_channel::Receiver<async_channel::Sender<Push>>,
    links: Arc<AtomicUsize>,
}

impl App {
    fn start(devices: Vec<PairedDevice>) -> Self {
        Self::start_with(Secret::random(), devices)
    }

    fn start_with(secret: Secret, devices: Vec<PairedDevice>) -> Self {
        let (host, events) = Host::start(HostConfig {
            secret,
            relay: Relay::Off,
            info: HostInfo {
                name: "Test Mac".into(),
                helm_version: "0.0.0".into(),
            },
            devices,
        });
        let (links_out, pushes) = async_channel::unbounded();
        let app = Self {
            host,
            agrees: Arc::new(true.into()),
            seen: Arc::default(),
            pairings: Arc::default(),
            pushes,
            links: Arc::default(),
        };
        let (agrees, seen, pairings, links) = (
            app.agrees.clone(),
            app.seen.clone(),
            app.pairings.clone(),
            app.links.clone(),
        );
        tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                match event {
                    HostEvent::PairRequest {
                        name,
                        digits,
                        answer,
                    } => {
                        lock(&pairings).push((name, digits));
                        answer.send(agrees.load(Ordering::Relaxed));
                    }
                    HostEvent::Paired { saved, .. } => {
                        saved.send(true);
                    }
                    HostEvent::Connected { pushes, .. } => {
                        links.fetch_add(1, Ordering::Relaxed);
                        let _ = links_out.send(pushes).await;
                    }
                    HostEvent::Disconnected { .. } => {
                        links.fetch_sub(1, Ordering::Relaxed);
                    }
                    HostEvent::Asked { call, answer, .. } => {
                        lock(&seen).push(call.clone());
                        // Long enough for a second try to overlap.
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        answer.send(Ok(Response::Done));
                    }
                    HostEvent::Failed(error) => panic!("{error}"),
                    HostEvent::Started | HostEvent::Path { .. } => {}
                }
            }
        });
        app
    }

    async fn code(&self) -> Ticket {
        self.host.show_code().await.unwrap()
    }

    fn seen(&self) -> Vec<Call> {
        lock(&self.seen).clone()
    }
}

fn commit(message: &str) -> Action {
    Action::Commit {
        root: GitRoot::Thread {
            id: ThreadId::new(),
        },
        message: message.into(),
        tree: "abc".into(),
    }
}

async fn paired() -> (App, Phone, PairedHost) {
    let (app, phone) = (App::start(vec![]), Phone::new().await);
    let host = phone.pair(&app.code().await).await.unwrap();
    (app, phone, host)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_pairs_connects_asks_and_hears() {
    let (app, phone) = (App::start(vec![]), Phone::new().await);
    let ticket = app.code().await;
    // It goes through the QR code's text.
    let ticket = Ticket::decode(&ticket.encode()).unwrap();
    let mut digits = None;
    let host = device::pair(&phone.endpoint, &ticket, &phone.info(), |shown| {
        digits = Some(shown)
    })
    .await
    .unwrap();
    assert_eq!(host.info.name, "Test Mac");
    // The human sees a clean name and the digits the phone shows.
    let asked = lock(&app.pairings).clone();
    assert_eq!(asked, [("Test phone".to_string(), digits.unwrap())]);

    let session = phone.connect(&host).await.unwrap();
    assert!(!session.is_relayed());
    let request = Request::NewThread(NewThread {
        project: ProjectId::new(),
        harness: "fake".into(),
        model: None,
        reasoning: None,
        text: "hello".into(),
    });
    let answer = session.request(request.clone(), None).await.unwrap();
    assert_eq!(answer, Response::Done);
    assert_eq!(app.seen(), [Call::Request(request)]);

    let push = Push::Overview {
        overview: Overview::default(),
    };
    let pushes = app.pushes.recv().await.unwrap();
    pushes.send(push.clone()).await.unwrap();
    assert_eq!(session.next_push().await.unwrap(), push);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_works_once_and_only_whole() {
    let (app, phone) = (App::start(vec![]), Phone::new().await);
    let ticket = app.code().await;
    let refused = |result: Result<PairedHost, DeviceError>| {
        matches!(result, Err(DeviceError::PairingRefused(PairRefusal::Code)))
    };
    let wrong = Ticket {
        secret: [1; 32],
        ..ticket.clone()
    };
    assert!(refused(phone.pair(&wrong).await));
    // A wrong guess doesn't spoil it.
    phone.pair(&ticket).await.unwrap();
    let other = Phone::new().await;
    assert!(refused(other.pair(&ticket).await), "used already");

    // A new code replaces the one before, and hiding it ends it.
    let (before, now) = (app.code().await, app.code().await);
    assert!(refused(other.pair(&before).await));
    app.host.hide_code();
    assert!(refused(other.pair(&now).await));
    assert_eq!(lock(&app.pairings).len(), 1, "the human was asked once");
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_needs_the_human() {
    let (app, phone) = (App::start(vec![]), Phone::new().await);
    app.agrees.store(false, Ordering::Relaxed);
    let ticket = app.code().await;
    assert!(matches!(
        phone.pair(&ticket).await,
        Err(DeviceError::PairingRefused(PairRefusal::Declined))
    ));
    let host = PairedHost {
        id: ticket.host,
        key: Secret::random(),
        address: ticket.address,
        info: HostInfo {
            name: String::new(),
            helm_version: String::new(),
        },
    };
    assert!(matches!(
        phone.connect(&host).await,
        Err(DeviceError::NotPaired)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_copied_network_keys_get_nothing() {
    let (app, phone, host) = paired().await;
    // Not on the list.
    let stranger = Phone::new().await;
    assert!(matches!(
        stranger.connect(&host).await,
        Err(DeviceError::NotPaired)
    ));
    // On the list, without the key from pairing: what someone has who broke
    // or copied only the endpoint key.
    let without = PairedHost {
        key: Secret::random(),
        ..host.clone()
    };
    assert!(matches!(
        phone.connect(&without).await,
        Err(DeviceError::NotPaired)
    ));
    assert!(app.seen().is_empty());
    assert_eq!(app.links.load(Ordering::Relaxed), 0);
    phone.connect(&host).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_cannot_prove_itself_is_refused() {
    let (_app, phone, host) = paired().await;
    // Another host with the right phone on its list but not its key.
    let impostor = App::start(vec![PairedDevice {
        id: phone.id(),
        name: "phone".into(),
        key: Secret::random(),
        signing: phone.keys.public(),
    }]);
    let theirs = impostor.code().await;
    let redirected = PairedHost {
        id: theirs.host,
        address: theirs.address,
        ..host
    };
    // It can't check the phone's proof, so it sends the phone away.
    assert!(matches!(
        phone.connect(&redirected).await,
        Err(DeviceError::NotPaired)
    ));
    assert!(impostor.seen().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_welcome_without_the_key_is_refused() {
    // Someone at the host's endpoint id who doesn't hold the pairing key and
    // lets everyone in, to see what the phone would send.
    let endpoint = net::bind(
        &Secret::random(),
        &Relay::Off,
        vec![REMOTE_ALPN.to_vec(), PAIR_ALPN.to_vec()],
    )
    .await
    .unwrap();
    let phone = Phone::new().await;
    let host = PairedHost {
        id: *endpoint.id().as_bytes(),
        key: Secret::random(),
        address: net::address(&endpoint, &Relay::Off),
        info: HostInfo {
            name: "Mac".into(),
            helm_version: "0".into(),
        },
    };
    let ticket = Ticket {
        host: host.id,
        secret: *host.key.bytes(),
        address: host.address.clone(),
        name: "Mac".into(),
    };
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            // The phone tries again after a connection that didn't work out.
            let Ok(connecting) = incoming.accept() else {
                continue;
            };
            let Ok(connection) = connecting.await else {
                continue;
            };
            let guess = Bytes::from(random::<32>());
            if connection.alpn() == REMOTE_ALPN {
                let Ok((send, _recv, _)) = first_frame::<Hello>(&connection).await else {
                    continue;
                };
                let welcome = HelloReply::Welcome {
                    proof: guess.clone(),
                    host: HostInfo {
                        name: "Mac".into(),
                        helm_version: "0".into(),
                    },
                    nonce: guess,
                    address: Default::default(),
                };
                let _ = say_last(&connection, send, &welcome).await;
            } else {
                let Ok((send, _recv, _)) = first_frame::<PairHello>(&connection).await else {
                    continue;
                };
                let confirm = PairReply::Confirm { proof: guess };
                let _ = say_last(&connection, send, &confirm).await;
            }
        }
    });
    assert!(matches!(
        phone.connect(&host).await,
        Err(DeviceError::WrongHost)
    ));
    assert!(matches!(
        phone.pair(&ticket).await,
        Err(DeviceError::WrongHost)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_phone_ends_its_connection_for_good() {
    let (app, phone, host) = paired().await;
    let session = phone.connect(&host).await.unwrap();
    session.request(Request::Overview, None).await.unwrap();
    app.host.remove(phone.id());
    assert!(matches!(
        session.next_push().await,
        Err(DeviceError::NotPaired)
    ));
    assert!(matches!(
        session.request(Request::Overview, None).await,
        Err(DeviceError::NotPaired)
    ));
    assert!(matches!(
        phone.connect(&host).await,
        Err(DeviceError::NotPaired)
    ));
    assert_eq!(app.seen().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_need_fresh_signatures_from_this_phone() {
    let (app, phone, host) = paired().await;
    let session = phone.connect(&host).await.unwrap();
    let refused = |result: Result<Response, DeviceError>| {
        matches!(
            result,
            Err(DeviceError::Refused(RemoteError {
                code: ErrorCode::Signature,
                ..
            }))
        )
    };
    let good = phone.sign(&session, &commit("one"));
    session.signed(good.clone(), None).await.unwrap();
    assert!(
        refused(session.signed(good.clone(), None).await),
        "replayed"
    );

    // Signed for this connection, then changed.
    let mut changed = phone.sign(&session, &commit("two"));
    changed.action = serde_json::to_string(&commit("three")).unwrap();
    assert!(refused(session.signed(changed, None).await));

    // Someone with the phone's connection but not its Secure Enclave.
    let thief = Phone::new().await;
    let forged = thief.sign(&session, &commit("four"));
    assert!(refused(session.signed(forged, None).await));

    // A signature from one connection doesn't work on the next.
    let kept = phone.sign(&session, &commit("five"));
    let again = phone.connect(&host).await.unwrap();
    assert!(refused(again.signed(kept, None).await));
    let fresh = phone.sign(&again, &commit("six"));
    again.signed(fresh, None).await.unwrap();

    let seen = app.seen();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|call| matches!(call, Call::Action(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_tried_again_is_done_once() {
    let (app, phone, host) = paired().await;
    let session = phone.connect(&host).await.unwrap();
    let prompt = Request::SendPrompt {
        thread: ThreadId::new(),
        text: "run it".into(),
    };
    let once = Some("a1".to_string());
    // Twice at once, then again on a new connection.
    let (first, second) = tokio::join!(
        session.request(prompt.clone(), once.clone()),
        session.request(prompt.clone(), once.clone())
    );
    assert_eq!(
        (first.unwrap(), second.unwrap()),
        (Response::Done, Response::Done)
    );
    let again = phone.connect(&host).await.unwrap();
    again.request(prompt.clone(), once).await.unwrap();
    assert_eq!(app.seen().len(), 1);
    // Another id is another request.
    again.request(prompt, Some("a2".into())).await.unwrap();
    assert_eq!(app.seen().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn connecting_again_replaces_the_old_connection() {
    let (app, phone, host) = paired().await;
    let first = phone.connect(&host).await.unwrap();
    let second = phone.connect(&host).await.unwrap();
    assert!(matches!(first.next_push().await, Err(DeviceError::Lost(_))));
    second.request(Request::Overview, None).await.unwrap();
    for _ in 0..100 {
        if app.links.load(Ordering::Relaxed) == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the first connection is still counted");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_stops_and_starts_keeps_its_phones() {
    let secret = Secret::random();
    let app = App::start_with(secret.clone(), vec![]);
    let phone = Phone::new().await;
    let host = phone.pair(&app.code().await).await.unwrap();
    let session = phone.connect(&host).await.unwrap();
    drop(app);
    assert!(matches!(
        session.next_push().await,
        Err(DeviceError::Lost(_))
    ));

    let saved = PairedDevice {
        id: phone.id(),
        name: "phone".into(),
        key: host.key.clone(),
        signing: phone.keys.public(),
    };
    let app = App::start_with(secret, vec![saved]);
    // The address is new; the id is the same.
    let host = PairedHost {
        address: app.code().await.address,
        ..host
    };
    phone.connect(&host).await.unwrap();
}

#[test]
fn names_from_strangers_are_fit_to_show() {
    assert_eq!(device_name("  Sam's\n iPhone "), "Sam's iPhone");
    assert_eq!(device_name("\u{202e}\u{200b}"), "Phone");
    assert_eq!(device_name(&"é".repeat(100)).len(), MAX_NAME);
}

#[test]
fn a_device_that_asks_too_much_waits() {
    let start = Instant::now();
    let mut pace = Pace::new(start);
    for _ in 0..BURST as usize {
        assert_eq!(pace.next(start), Duration::ZERO);
    }
    let wait = pace.next(start);
    assert!(wait > Duration::from_millis(40) && wait < Duration::from_millis(60));
    // It recovers.
    assert_eq!(pace.next(start + Duration::from_secs(10)), Duration::ZERO);
}

#[test]
fn strangers_do_not_fill_the_log() {
    let mut refusals = Refusals::default();
    let start = Instant::now();
    assert_eq!(refusals.note(start), Some(0));
    assert_eq!(refusals.note(start + Duration::from_secs(1)), None);
    assert_eq!(refusals.note(start + Duration::from_secs(2)), None);
    assert_eq!(refusals.note(start + Duration::from_secs(40)), Some(2));
}

#[test]
fn only_so_many_answers_are_kept() {
    let mut answers = Answers::default();
    assert!(answers.claim("a".into()).1.is_some());
    assert!(answers.claim("a".into()).1.is_none());
    for n in 0..KEPT_ANSWERS {
        answers.claim(n.to_string());
    }
    assert_eq!(answers.kept.len(), KEPT_ANSWERS);
    assert!(answers.claim("a".into()).1.is_some(), "long forgotten");
}
