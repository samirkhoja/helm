//! The computer's side: an endpoint on its own thread that lets paired
//! devices in and passes what they ask for to the app.
//!
//! The app talks to it through two channels. [`Host`] takes commands (show a
//! pairing code, remove a device); [`HostEvent`]s come back, and the app
//! answers those that ask. A device gets nowhere near the app before:
//!
//! 1. its connection uses the post-quantum key exchange;
//! 2. its endpoint id is on the list of paired devices, which is checked
//!    before anything it sent is read;
//! 3. it proves it holds the key made while pairing.
//!
//! What needs the human's signature reaches the app as a [`Call::Action`],
//! and only this module makes those, once both signatures checked out.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use helm_remote_proto::{
    Action, Address, Bytes, ClientFrame, DeviceInfo, ErrorCode, Hello, HelloReply, HostInfo,
    MAX_HANDSHAKE_FRAME, MAX_NAME, PAIR_ALPN, PROTOCOL_VERSION, PairHello, PairRefusal, PairReply,
    Push, REMOTE_ALPN, RemoteError, Request, Response, ServerFrame, Signed, Ticket, clip,
};
use iroh::Endpoint;
use iroh::endpoint::{Connection, Incoming, RecvStream, SendStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::timeout;

use crate::crypto::{Channel, Prover, Secret, SigningKeys, random};
use crate::net::{self, End, NetError, Relay, close};

/// How long a pairing code works.
pub const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// How long the human has to confirm a pairing.
const CONFIRM: Duration = Duration::from_secs(2 * 60);
/// How long a stranger has to get through the first steps.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Connections in those first steps at once.
const STRANGERS: usize = 32;
/// The longest request: a long message, not a file.
const MAX_REQUEST: usize = 1024 * 1024;
/// Requests of one device being answered at once.
const IN_FLIGHT: usize = 32;
/// Requests a second, over time and in a burst.
const RATE: f64 = 20.;
const BURST: f64 = 80.;
/// Pushes waiting for the network, before the app waits too.
const PUSH_QUEUE: usize = 8;
/// Answers kept for each device, so a request tried again isn't done again.
const KEPT_ANSWERS: usize = 256;

/// A device that may connect.
#[derive(Clone, Debug)]
pub struct PairedDevice {
    /// Its endpoint id.
    pub id: [u8; 32],
    pub name: String,
    /// Made while pairing. Belongs in the credential store.
    pub key: Secret,
    pub signing: SigningKeys,
}

pub struct HostConfig {
    /// The endpoint's private key. Belongs in the credential store.
    pub secret: Secret,
    pub relay: Relay,
    pub info: HostInfo,
    pub devices: Vec<PairedDevice>,
}

/// One connection of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LinkId(u64);

/// Something a device asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// A paired phone is enough for this. Never [`Request::Signed`].
    Request(Request),
    /// The human signed this, just now.
    Action(Action),
}

/// Where an answer goes. Dropping it answers "no".
#[derive(Debug)]
pub struct Answer<T>(oneshot::Sender<T>);

impl<T> Answer<T> {
    fn new() -> (Self, oneshot::Receiver<T>) {
        let (send, receive) = oneshot::channel();
        (Self(send), receive)
    }

    /// Whether someone still waited for it.
    pub fn send(self, value: T) -> bool {
        self.0.send(value).is_ok()
    }
}

#[derive(Debug)]
pub enum HostEvent {
    /// Remote access is up.
    Started,
    /// It couldn't start.
    Failed(String),
    /// A device proved it saw the pairing code, which is used up now. Ask
    /// the human whether to pair it.
    PairRequest {
        name: String,
        /// The device shows these too.
        digits: String,
        answer: Answer<bool>,
    },
    /// The human said yes: save the device, then answer whether that worked.
    Paired {
        device: PairedDevice,
        saved: Answer<bool>,
    },
    Connected {
        link: LinkId,
        device: [u8; 32],
        /// What to send it. Waits while the network is slower than the app.
        pushes: async_channel::Sender<Push>,
    },
    /// Whether its traffic goes through a relay.
    Path {
        link: LinkId,
        relayed: bool,
    },
    Asked {
        link: LinkId,
        call: Call,
        answer: Answer<Result<Response, RemoteError>>,
    },
    Disconnected {
        link: LinkId,
    },
}

enum Command {
    ShowCode(oneshot::Sender<Ticket>),
    HideCode,
    Remove([u8; 32]),
    Stop,
}

/// Remote access while it's on. Dropping it turns it off.
pub struct Host {
    commands: mpsc::UnboundedSender<Command>,
}

impl Host {
    /// Starts listening, on a thread of its own.
    pub fn start(config: HostConfig) -> (Self, async_channel::Receiver<HostEvent>) {
        let (commands, inbox) = mpsc::unbounded_channel();
        let (events, outbox) = async_channel::unbounded();
        let failed = events.clone();
        let started = std::thread::Builder::new()
            .name("helm-remote".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("helm-remote")
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(run(config, inbox, events)),
                    Err(error) => {
                        let _ = events.try_send(HostEvent::Failed(error.to_string()));
                    }
                }
            });
        if let Err(error) = started {
            let _ = failed.try_send(HostEvent::Failed(error.to_string()));
        }
        (Self { commands }, outbox)
    }

    /// Makes a pairing code; the one before stops working. It works once,
    /// for [`CODE_LIFETIME`].
    pub fn show_code(&self) -> oneshot::Receiver<Ticket> {
        let (send, receive) = oneshot::channel();
        let _ = self.commands.send(Command::ShowCode(send));
        receive
    }

    /// Makes the pairing code stop working.
    pub fn hide_code(&self) {
        let _ = self.commands.send(Command::HideCode);
    }

    /// Forgets a device and closes its connection.
    pub fn remove(&self, device: [u8; 32]) {
        let _ = self.commands.send(Command::Remove(device));
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
    }
}

struct PairingCode {
    secret: Secret,
    expires: Instant,
}

struct Shared {
    endpoint: Endpoint,
    relay: Relay,
    info: HostInfo,
    events: async_channel::Sender<HostEvent>,
    devices: Mutex<HashMap<[u8; 32], PairedDevice>>,
    code: Mutex<Option<PairingCode>>,
    links: Mutex<HashMap<[u8; 32], (LinkId, Connection)>>,
    answers: Mutex<HashMap<[u8; 32], Answers>>,
    refusals: Mutex<Refusals>,
    next_link: AtomicU64,
}

impl Shared {
    fn address(&self) -> Address {
        net::address(&self.endpoint, &self.relay)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn run(
    config: HostConfig,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: async_channel::Sender<HostEvent>,
) {
    let alpns = vec![PAIR_ALPN.to_vec(), REMOTE_ALPN.to_vec()];
    let endpoint = match net::bind(&config.secret, &config.relay, alpns).await {
        Ok(endpoint) => endpoint,
        Err(error) => {
            let _ = events.send(HostEvent::Failed(error.to_string())).await;
            return;
        }
    };
    let shared = Arc::new(Shared {
        endpoint: endpoint.clone(),
        relay: config.relay,
        info: config.info,
        events,
        devices: Mutex::new(
            config
                .devices
                .into_iter()
                .map(|device| (device.id, device))
                .collect(),
        ),
        code: Mutex::new(None),
        links: Mutex::default(),
        answers: Mutex::default(),
        refusals: Mutex::default(),
        next_link: AtomicU64::new(1),
    });
    let _ = shared.events.send(HostEvent::Started).await;
    let strangers = Arc::new(Semaphore::new(STRANGERS));
    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                match strangers.clone().try_acquire_owned() {
                    Ok(permit) => {
                        tokio::spawn(meet(shared.clone(), incoming, permit));
                    }
                    Err(_) => incoming.refuse(),
                }
            }
            command = commands.recv() => match command {
                Some(Command::ShowCode(reply)) => {
                    tokio::spawn(show_code(shared.clone(), reply));
                }
                Some(Command::HideCode) => *lock(&shared.code) = None,
                Some(Command::Remove(device)) => shared.remove(&device),
                Some(Command::Stop) | None => break,
            },
        }
    }
    for (_, connection) in std::mem::take(&mut *lock(&shared.links)).into_values() {
        connection.close(close::SHUTDOWN.into(), b"remote access is off");
    }
    let _ = timeout(Duration::from_secs(3), endpoint.close()).await;
}

async fn show_code(shared: Arc<Shared>, reply: oneshot::Sender<Ticket>) {
    // The code should name the relay, so wait for one; without a network
    // the code still works nearby.
    if shared.relay != Relay::Off {
        let _ = timeout(Duration::from_secs(6), shared.endpoint.online()).await;
    }
    let secret = Secret::random();
    let ticket = Ticket {
        host: *shared.endpoint.id().as_bytes(),
        secret: *secret.bytes(),
        address: shared.address(),
        name: clip(&shared.info.name, MAX_NAME),
    };
    *lock(&shared.code) = Some(PairingCode {
        secret,
        expires: Instant::now() + CODE_LIFETIME,
    });
    if reply.send(ticket).is_err() {
        // Nobody is showing it.
        *lock(&shared.code) = None;
    }
}

/// The first steps of a connection, from someone who may be anyone.
async fn meet(shared: Arc<Shared>, incoming: Incoming, stranger: OwnedSemaphorePermit) {
    let connecting = async { incoming.accept().map_err(drop)?.await.map_err(drop) };
    let Ok(Ok(connection)) = timeout(HANDSHAKE, connecting).await else {
        return;
    };
    if let Err(error) = net::check_key_exchange(&connection) {
        shared.refused(&error.to_string());
        return;
    }
    let Ok(channel) = net::channel(&shared.endpoint, &connection, End::Host) else {
        return;
    };
    let result = if connection.alpn() == PAIR_ALPN {
        pair(&shared, &connection, channel, stranger).await
    } else {
        serve(&shared, &connection, channel, stranger).await
    };
    if let Err(error) = result {
        tracing::debug!(%error, "a remote connection ended");
        connection.close(close::PROTOCOL.into(), b"");
    }
}

async fn first_frame<T: serde::de::DeserializeOwned>(
    connection: &Connection,
) -> Result<(SendStream, RecvStream, T), NetError> {
    let read = async {
        let (send, mut recv) = connection
            .accept_bi()
            .await
            .map_err(|error| NetError::Lost(error.to_string()))?;
        let message = net::read_frame(&mut recv, MAX_HANDSHAKE_FRAME)
            .await?
            .ok_or_else(|| NetError::Lost("it said nothing".into()))?;
        Ok((send, recv, message))
    };
    timeout(HANDSHAKE, read)
        .await
        .map_err(|_| NetError::Lost("it said nothing".into()))?
}

/// Sends the last message of a stream, and gives it time to arrive.
async fn say_last<T: serde::Serialize>(
    connection: &Connection,
    mut send: SendStream,
    message: &T,
) -> Result<(), NetError> {
    net::write_frame(&mut send, message).await?;
    let _ = send.finish();
    let _ = timeout(Duration::from_secs(5), connection.closed()).await;
    connection.close(close::DONE.into(), b"");
    Ok(())
}

async fn pair(
    shared: &Arc<Shared>,
    connection: &Connection,
    channel: Channel,
    stranger: OwnedSemaphorePermit,
) -> Result<(), NetError> {
    let (mut send, _recv, hello) = first_frame::<PairHello>(connection).await?;
    let refuse = |reason| PairReply::Refused { reason };
    if hello.version != PROTOCOL_VERSION {
        return say_last(connection, send, &refuse(PairRefusal::Version)).await;
    }
    let Some(secret) = shared.take_code(&channel, &hello) else {
        shared.refused("a wrong pairing code");
        return say_last(connection, send, &refuse(PairRefusal::Code)).await;
    };
    drop(stranger);
    let device = serde_json::from_str::<DeviceInfo>(&hello.device)
        .ok()
        .and_then(|info| {
            Some(PairedDevice {
                id: channel.device,
                name: device_name(&info.name),
                key: channel.device_key(&secret),
                signing: SigningKeys::new(info.p256.as_ref(), info.mldsa.as_ref())?,
            })
        });
    let Some(device) = device else {
        return say_last(connection, send, &refuse(PairRefusal::Code)).await;
    };
    let confirm = PairReply::Confirm {
        proof: channel.prove(&secret, Prover::PairingHost, hello.device.as_bytes()),
    };
    net::write_frame(&mut send, &confirm).await?;

    let (answer, answered) = Answer::new();
    shared.tell(HostEvent::PairRequest {
        name: device.name.clone(),
        digits: channel.pairing_digits(&secret),
        answer,
    });
    let agreed = tokio::select! {
        answered = timeout(CONFIRM, answered) => matches!(answered, Ok(Ok(true))),
        // The phone gave up.
        _ = connection.closed() => false,
    };
    if !agreed {
        return say_last(connection, send, &refuse(PairRefusal::Declined)).await;
    }
    let (saved, was_saved) = Answer::new();
    shared.tell(HostEvent::Paired {
        device: device.clone(),
        saved,
    });
    if !was_saved.await.unwrap_or(false) {
        return say_last(connection, send, &refuse(PairRefusal::Declined)).await;
    }
    lock(&shared.devices).insert(device.id, device);
    let paired = PairReply::Paired {
        host: shared.info.clone(),
        address: shared.address(),
    };
    say_last(connection, send, &paired).await
}

/// A name a stranger chose, made fit to show.
fn device_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        // Characters that reorder or hide text around them.
        .filter(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'))
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    match clip(&name, MAX_NAME) {
        name if name.is_empty() => "Phone".into(),
        name => name,
    }
}

async fn serve(
    shared: &Arc<Shared>,
    connection: &Connection,
    channel: Channel,
    stranger: OwnedSemaphorePermit,
) -> Result<(), NetError> {
    let not_paired = |why: &str| {
        shared.refused(why);
        connection.close(close::NOT_PAIRED.into(), b"not paired");
        Ok(())
    };
    // Before anything it sent is read.
    let Some(device) = lock(&shared.devices).get(&channel.device).cloned() else {
        return not_paired("a device that isn't paired");
    };
    let (mut send, recv, hello) = first_frame::<Hello>(connection).await?;
    let version = hello.version.to_be_bytes();
    if !channel.check(&device.key, Prover::Device, &version, &hello.proof) {
        return not_paired("a device that didn't prove it's paired");
    }
    if hello.version != PROTOCOL_VERSION {
        let version = HelloReply::Version {
            version: PROTOCOL_VERSION,
        };
        return say_last(connection, send, &version).await;
    }
    drop(stranger);

    let link = LinkId(shared.next_link.fetch_add(1, Ordering::Relaxed));
    if !shared.link(&device.id, link, connection) {
        return not_paired("a device that was just removed");
    }
    let nonce = Bytes::from(random::<32>());
    let welcome = HelloReply::Welcome {
        proof: channel.prove(&device.key, Prover::Host, nonce.as_ref()),
        host: shared.info.clone(),
        nonce: nonce.clone(),
        address: shared.address(),
    };
    let greeted = async {
        net::write_frame(&mut send, &welcome).await?;
        let stream = connection
            .open_uni()
            .await
            .map_err(|error| NetError::Lost(error.to_string()))?;
        // Answers go ahead of pushes.
        let _ = stream.set_priority(-1);
        Ok::<_, NetError>(stream)
    }
    .await;
    let result = match greeted {
        Ok(pushes) => {
            let peer = Peer {
                shared: shared.clone(),
                link,
                device,
                channel,
                nonce,
                counter: Mutex::new(0),
            };
            Arc::new(peer).run(connection, send, recv, pushes).await
        }
        Err(error) => Err(error),
    };
    shared.unlink(connection.remote_id().as_bytes(), link);
    shared.tell(HostEvent::Disconnected { link });
    result
}

/// A device that got in.
struct Peer {
    shared: Arc<Shared>,
    link: LinkId,
    device: PairedDevice,
    channel: Channel,
    nonce: Bytes,
    /// The highest counter a signed action used on this connection.
    counter: Mutex<u64>,
}

impl Peer {
    async fn run(
        self: Arc<Self>,
        connection: &Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        mut push_stream: SendStream,
    ) -> Result<(), NetError> {
        let (pushes, queued) = async_channel::bounded::<Push>(PUSH_QUEUE);
        self.shared.tell(HostEvent::Connected {
            link: self.link,
            device: self.device.id,
            pushes,
        });
        let (answers, mut answered) = mpsc::unbounded_channel::<ServerFrame>();
        let write_answers = async {
            while let Some(frame) = answered.recv().await {
                match net::write_frame(&mut send, &frame).await {
                    Err(NetError::Frame(error)) => {
                        let result = Err(RemoteError::failed(format!("Too much to send: {error}")));
                        let short = ServerFrame {
                            id: frame.id,
                            result,
                        };
                        net::write_frame(&mut send, &short).await?;
                    }
                    other => other?,
                }
            }
            Ok(())
        };
        let write_pushes = async {
            while let Ok(push) = queued.recv().await {
                match net::write_frame(&mut push_stream, &push).await {
                    Err(NetError::Frame(error)) => {
                        tracing::warn!(%error, "left out a push that's too long")
                    }
                    other => other?,
                }
            }
            // The app is done with this device.
            Ok(())
        };
        let read_requests = async {
            let places = Arc::new(Semaphore::new(IN_FLIGHT));
            let mut pace = Pace::new(Instant::now());
            while let Some(frame) = net::read_frame::<ClientFrame>(&mut recv, MAX_REQUEST).await? {
                tokio::time::sleep(pace.next(Instant::now())).await;
                let place = places.clone().acquire_owned().await;
                let (peer, answers) = (self.clone(), answers.clone());
                tokio::spawn(async move {
                    let result = peer.answer(frame.once, frame.request).await;
                    let _ = answers.send(ServerFrame {
                        id: frame.id,
                        result,
                    });
                    drop(place);
                });
            }
            Ok(())
        };
        let watch_path = async {
            let mut said = None;
            loop {
                let relayed = net::is_relayed(connection);
                if said != Some(relayed) {
                    said = Some(relayed);
                    self.shared.tell(HostEvent::Path {
                        link: self.link,
                        relayed,
                    });
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        };
        let result = tokio::select! {
            result = write_answers => result,
            result = write_pushes => result,
            result = read_requests => result,
            () = watch_path => Ok(()),
            _ = connection.closed() => Ok(()),
        };
        if result.is_ok() {
            connection.close(close::DONE.into(), b"");
        }
        result
    }

    /// Answers a request: with the answer it got before, if it's one that
    /// was tried again.
    async fn answer(
        self: Arc<Self>,
        once: Option<String>,
        request: Request,
    ) -> Result<Response, RemoteError> {
        let Some(once) = once else {
            return self.dispatch(request).await;
        };
        if once.is_empty() || once.len() > 64 {
            return Err(RemoteError::new(
                ErrorCode::Invalid,
                "That isn't a valid id.",
            ));
        }
        let (mut result, first) = lock(&self.shared.answers)
            .entry(self.device.id)
            .or_default()
            .claim(once);
        if let Some(first) = first {
            // On its own, so it finishes even if this connection doesn't.
            let peer = self.clone();
            tokio::spawn(async move {
                let result = peer.dispatch(request).await;
                let _ = first.send(Some(result));
            });
        }
        match result.wait_for(Option::is_some).await {
            Ok(result) => result.clone().expect("waited for it"),
            Err(_) => Err(RemoteError::failed("Helm couldn't answer that.")),
        }
    }

    /// Passes a request to the app, once any signatures it needs check out.
    async fn dispatch(&self, request: Request) -> Result<Response, RemoteError> {
        let call = match request {
            Request::Signed(signed) => Call::Action(self.check(&signed)?),
            request => Call::Request(request),
        };
        let (answer, answered) = Answer::new();
        self.shared.tell(HostEvent::Asked {
            link: self.link,
            call,
            answer,
        });
        answered
            .await
            .unwrap_or_else(|_| Err(RemoteError::failed("Helm couldn't answer that.")))
    }

    fn check(&self, signed: &Signed) -> Result<Action, RemoteError> {
        let refuse = |message: &str| RemoteError::new(ErrorCode::Signature, message);
        let Channel { host, device, .. } = &self.channel;
        let valid = self
            .device
            .signing
            .check(host, device, self.nonce.as_ref(), signed);
        if !valid {
            tracing::warn!(device = %self.device.name, "refused an action with wrong signatures");
            return Err(refuse(
                "The signature doesn't match. Pair this phone again if its Face ID changed.",
            ));
        }
        let mut last = lock(&self.counter);
        if signed.counter <= *last {
            tracing::warn!(device = %self.device.name, "refused an action that was sent before");
            return Err(refuse("That was sent before."));
        }
        *last = signed.counter;
        drop(last);
        serde_json::from_str(&signed.action)
            .map_err(|_| RemoteError::new(ErrorCode::Invalid, "Helm doesn't know that action."))
    }
}

impl Shared {
    fn tell(&self, event: HostEvent) {
        let _ = self.events.try_send(event);
    }

    /// The code's secret, if `hello` proves the device saw it. That uses it
    /// up. A wrong proof doesn't, so nobody can spoil a code by guessing.
    fn take_code(&self, channel: &Channel, hello: &PairHello) -> Option<Secret> {
        let mut code = lock(&self.code);
        let current = code.as_ref()?;
        if current.expires <= Instant::now() {
            *code = None;
            return None;
        }
        let right = channel.check(
            &current.secret,
            Prover::PairingDevice,
            hello.device.as_bytes(),
            &hello.proof,
        );
        if !right {
            return None;
        }
        code.take().map(|code| code.secret)
    }

    /// Makes `connection` the device's one connection. False if the device
    /// was removed meanwhile.
    fn link(&self, device: &[u8; 32], link: LinkId, connection: &Connection) -> bool {
        let devices = lock(&self.devices);
        if !devices.contains_key(device) {
            return false;
        }
        // A phone that changed networks connects again before the old
        // connection times out.
        let before = lock(&self.links).insert(*device, (link, connection.clone()));
        if let Some((_, before)) = before {
            before.close(close::REPLACED.into(), b"connected again");
        }
        true
    }

    fn unlink(&self, device: &[u8; 32], link: LinkId) {
        let mut links = lock(&self.links);
        if links
            .get(device)
            .is_some_and(|(current, _)| *current == link)
        {
            links.remove(device);
        }
    }

    fn remove(&self, device: &[u8; 32]) {
        // Held together, so a connection can't slip in between.
        let mut devices = lock(&self.devices);
        devices.remove(device);
        lock(&self.answers).remove(device);
        if let Some((_, connection)) = lock(&self.links).remove(device) {
            connection.close(close::NOT_PAIRED.into(), b"not paired");
        }
    }

    fn refused(&self, why: &str) {
        if let Some(others) = lock(&self.refusals).note(Instant::now()) {
            tracing::warn!(why, others, "refused a remote connection");
        }
    }
}

/// Keeps strangers from filling the log.
#[derive(Default)]
struct Refusals {
    logged: Option<Instant>,
    since: u32,
}

impl Refusals {
    /// How many went unlogged before this one, if this one should be logged.
    fn note(&mut self, now: Instant) -> Option<u32> {
        const EVERY: Duration = Duration::from_secs(30);
        if self
            .logged
            .is_some_and(|logged| now.duration_since(logged) < EVERY)
        {
            self.since += 1;
            return None;
        }
        self.logged = Some(now);
        Some(std::mem::take(&mut self.since))
    }
}

type Kept = watch::Receiver<Option<Result<Response, RemoteError>>>;

/// A device's latest answers, by the id it gave each request.
#[derive(Default)]
struct Answers {
    kept: HashMap<String, Kept>,
    order: VecDeque<String>,
}

impl Answers {
    /// The answer to `once`, now or once there is one. The first to ask also
    /// gets where to put it.
    #[allow(clippy::type_complexity)]
    fn claim(
        &mut self,
        once: String,
    ) -> (
        Kept,
        Option<watch::Sender<Option<Result<Response, RemoteError>>>>,
    ) {
        if let Some(kept) = self.kept.get(&once) {
            return (kept.clone(), None);
        }
        let (send, kept) = watch::channel(None);
        self.kept.insert(once.clone(), kept.clone());
        self.order.push_back(once);
        while self.order.len() > KEPT_ANSWERS {
            if let Some(oldest) = self.order.pop_front() {
                self.kept.remove(&oldest);
            }
        }
        (kept, Some(send))
    }
}

/// Slows a device down when it asks for too much.
struct Pace {
    left: f64,
    at: Instant,
}

impl Pace {
    fn new(now: Instant) -> Self {
        Self {
            left: BURST,
            at: now,
        }
    }

    /// How long the next request waits.
    fn next(&mut self, now: Instant) -> Duration {
        let passed = now.saturating_duration_since(self.at).as_secs_f64();
        self.left = (self.left + passed * RATE).min(BURST) - 1.;
        self.at = now;
        Duration::from_secs_f64((-self.left / RATE).max(0.))
    }
}

#[cfg(test)]
mod tests;
