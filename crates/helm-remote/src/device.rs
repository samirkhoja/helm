//! The phone's side of the connection: pairing with a host, connecting to
//! it, and asking it for things.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use helm_remote_proto::{
    Address, Bytes, ClientFrame, DeviceInfo, Hello, HelloReply, HostInfo, MAX_FRAME,
    MAX_HANDSHAKE_FRAME, PAIR_ALPN, PROTOCOL_VERSION, PairHello, PairRefusal, PairReply, Push,
    REMOTE_ALPN, RemoteError, Request, Response, ServerFrame, Signed, Ticket, signing_bytes,
};
use iroh::Endpoint;
use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::crypto::{Channel, Prover, Secret};
use crate::net::{self, End, NetError, close};

/// How long to try to reach the host. A relay takes a few round trips.
const CONNECT: Duration = Duration::from_secs(10);
/// How long the host has to answer once connected.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How long the human has to confirm on the host.
const CONFIRM: Duration = Duration::from_secs(150);

/// What the device keeps about a host it paired with. `key` belongs in the
/// device's own credential store.
#[derive(Clone, Debug)]
pub struct PairedHost {
    /// The host's endpoint id.
    pub id: [u8; 32],
    pub key: Secret,
    pub address: Address,
    pub info: HostInfo,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    /// The computer is off, asleep or without a network.
    #[error("Your computer can't be reached. Check that it's awake and Helm is open.")]
    Unreachable(#[source] NetError),
    #[error("{}", .0.message())]
    PairingRefused(PairRefusal),
    /// It isn't the computer that made the code, or it didn't prove it.
    #[error("This isn't the computer that you paired with.")]
    WrongHost,
    #[error("This phone isn't paired with that computer anymore. Pair it again in Helm.")]
    NotPaired,
    #[error("Helm on your computer is another version. Update Helm on both.")]
    Version,
    #[error("The connection was lost.")]
    Lost(#[source] NetError),
    /// The host's answer to a request.
    #[error(transparent)]
    Refused(#[from] RemoteError),
}

/// What a connection that ended means: the host says why when it's the one
/// to end it.
fn lost(connection: &Connection, error: NetError) -> DeviceError {
    match connection.close_reason() {
        Some(ConnectionError::ApplicationClosed(reason))
            if reason.error_code == close::NOT_PAIRED.into() =>
        {
            DeviceError::NotPaired
        }
        _ => DeviceError::Lost(error),
    }
}

async fn dial(
    endpoint: &Endpoint,
    host: &[u8; 32],
    address: &Address,
    alpn: &[u8],
) -> Result<(Connection, Channel), DeviceError> {
    let to = net::dial_address(host, address).map_err(DeviceError::Unreachable)?;
    let connection = timeout(CONNECT, endpoint.connect(to, alpn))
        .await
        .map_err(|_| NetError::Connect("it took too long".into()))
        .and_then(|connected| connected.map_err(|error| NetError::Connect(error.to_string())))
        .map_err(DeviceError::Unreachable)?;
    net::check_key_exchange(&connection).map_err(DeviceError::Lost)?;
    let channel = net::channel(endpoint, &connection, End::Device).map_err(DeviceError::Lost)?;
    Ok((connection, channel))
}

/// Pairs with the host that showed `ticket`. `confirming` gets the digits
/// both sides show while the human confirms on the host.
pub async fn pair(
    endpoint: &Endpoint,
    ticket: &Ticket,
    info: &DeviceInfo,
    confirming: impl FnOnce(String),
) -> Result<PairedHost, DeviceError> {
    let (connection, channel) = dial(endpoint, &ticket.host, &ticket.address, PAIR_ALPN).await?;
    let result = pair_over(&connection, &channel, ticket, info, confirming).await;
    connection.close(close::DONE.into(), b"");
    result
}

async fn pair_over(
    connection: &Connection,
    channel: &Channel,
    ticket: &Ticket,
    info: &DeviceInfo,
    confirming: impl FnOnce(String),
) -> Result<PairedHost, DeviceError> {
    let secret = Secret::new(ticket.secret);
    let device = serde_json::to_string(info).expect("plain data");
    let hello = PairHello {
        version: PROTOCOL_VERSION,
        proof: channel.prove(&secret, Prover::PairingDevice, device.as_bytes()),
        device: device.clone(),
    };
    let failed = |error| lost(connection, error);
    let (mut send, mut recv) = open_stream(connection).await.map_err(failed)?;
    net::write_frame(&mut send, &hello).await.map_err(failed)?;
    match next_reply(&mut recv, HANDSHAKE).await.map_err(failed)? {
        PairReply::Confirm { proof }
            if channel.check(&secret, Prover::PairingHost, device.as_bytes(), &proof) => {}
        PairReply::Refused { reason } => return Err(DeviceError::PairingRefused(reason)),
        PairReply::Confirm { .. } | PairReply::Paired { .. } => return Err(DeviceError::WrongHost),
    }
    confirming(channel.pairing_digits(&secret));
    match next_reply(&mut recv, CONFIRM).await.map_err(failed)? {
        PairReply::Paired { host, address } => Ok(PairedHost {
            id: ticket.host,
            key: channel.device_key(&secret),
            address,
            info: host,
        }),
        PairReply::Refused { reason } => Err(DeviceError::PairingRefused(reason)),
        PairReply::Confirm { .. } => Err(DeviceError::WrongHost),
    }
}

async fn open_stream(connection: &Connection) -> Result<(SendStream, RecvStream), NetError> {
    connection
        .open_bi()
        .await
        .map_err(|error| NetError::Lost(error.to_string()))
}

async fn next_reply<T: serde::de::DeserializeOwned>(
    recv: &mut RecvStream,
    within: Duration,
) -> Result<T, NetError> {
    timeout(within, net::read_frame(recv, MAX_HANDSHAKE_FRAME))
        .await
        .map_err(|_| NetError::Lost("no answer".into()))??
        .ok_or_else(|| NetError::Lost("it ended without an answer".into()))
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Response, RemoteError>>>>>;

/// A connection to a paired host, with both sides' proofs made.
pub struct Session {
    pub info: HostInfo,
    /// Where to find the host next time.
    pub address: Address,
    connection: Connection,
    channel: Channel,
    nonce: Bytes,
    counter: AtomicU64,
    next_id: AtomicU64,
    waiting: Waiting,
    outgoing: mpsc::UnboundedSender<ClientFrame>,
    /// The host's stream of pushes, once the first one has come.
    pushes: tokio::sync::Mutex<Option<RecvStream>>,
}

/// Connects to a host this device paired with.
pub async fn connect(endpoint: &Endpoint, host: &PairedHost) -> Result<Session, DeviceError> {
    let (connection, channel) = dial(endpoint, &host.id, &host.address, REMOTE_ALPN).await?;
    match greet(&connection, channel, &host.key).await {
        Ok(session) => Ok(session),
        Err(error) => {
            connection.close(close::DONE.into(), b"");
            Err(error)
        }
    }
}

async fn greet(
    connection: &Connection,
    channel: Channel,
    key: &Secret,
) -> Result<Session, DeviceError> {
    let failed = |error| lost(connection, error);
    let (mut send, mut recv) = open_stream(connection).await.map_err(failed)?;
    let hello = Hello {
        version: PROTOCOL_VERSION,
        proof: channel.prove(key, Prover::Device, &PROTOCOL_VERSION.to_be_bytes()),
    };
    net::write_frame(&mut send, &hello).await.map_err(failed)?;
    let reply = next_reply(&mut recv, HANDSHAKE).await.map_err(failed)?;
    let (info, nonce, address) = match reply {
        HelloReply::Welcome {
            proof,
            host,
            nonce,
            address,
        } if channel.check(key, Prover::Host, nonce.as_ref(), &proof) => (host, nonce, address),
        HelloReply::Welcome { .. } => return Err(DeviceError::WrongHost),
        HelloReply::Version { .. } => return Err(DeviceError::Version),
    };
    let waiting = Waiting::default();
    let (outgoing, mut frames) = mpsc::unbounded_channel::<ClientFrame>();
    // Both end with the connection.
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            if net::write_frame(&mut send, &frame).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn({
        let waiting = waiting.clone();
        async move {
            while let Ok(Some(frame)) = net::read_frame::<ServerFrame>(&mut recv, MAX_FRAME).await {
                if let Some(answer) = lock(&waiting).remove(&frame.id) {
                    let _ = answer.send(frame.result);
                }
            }
            // Whoever still waits hears that the connection is gone.
            lock(&waiting).clear();
        }
    });
    Ok(Session {
        info,
        address,
        connection: connection.clone(),
        channel,
        nonce,
        counter: AtomicU64::new(0),
        next_id: AtomicU64::new(1),
        waiting,
        outgoing,
        pushes: tokio::sync::Mutex::new(None),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Session {
    /// Asks the host for something. With `once`, asking again (after the
    /// connection was lost, say) never does it twice.
    pub async fn request(
        &self,
        request: Request,
        once: Option<String>,
    ) -> Result<Response, DeviceError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        lock(&self.waiting).insert(id, answer);
        let gone = || lost(&self.connection, NetError::Lost("it ended".into()));
        let sent = self.outgoing.send(ClientFrame { id, once, request });
        // The reader may have cleared the list just before this went in.
        if sent.is_err() || self.connection.close_reason().is_some() {
            lock(&self.waiting).remove(&id);
            return Err(gone());
        }
        tokio::select! {
            result = answered => Ok(result.map_err(|_| gone())??),
            _ = self.connection.closed() => {
                lock(&self.waiting).remove(&id);
                Err(gone())
            }
        }
    }

    /// The next thing the host sends on its own. Giving up on this halfway
    /// loses part of a message, so leave it running until it's done.
    pub async fn next_push(&self) -> Result<Push, DeviceError> {
        let failed = |error| lost(&self.connection, error);
        let mut pushes = self.pushes.lock().await;
        if pushes.is_none() {
            let stream = self.connection.accept_uni().await;
            *pushes = Some(stream.map_err(|error| failed(NetError::Lost(error.to_string())))?);
        }
        let stream = pushes.as_mut().expect("just opened");
        net::read_frame(stream, MAX_FRAME)
            .await
            .and_then(|push| push.ok_or_else(|| NetError::Lost("it ended".into())))
            .map_err(failed)
    }

    /// What the human's two signatures have to cover to do `action` (as
    /// JSON), and the counter that goes with them.
    pub fn to_sign(&self, action: &str) -> (u64, Vec<u8>) {
        let counter = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = signing_bytes(
            &self.channel.host,
            &self.channel.device,
            self.nonce.as_ref(),
            counter,
            action,
        );
        (counter, bytes)
    }

    /// Asks for an action the human signed (see [`Self::to_sign`]).
    pub async fn signed(
        &self,
        signed: Signed,
        once: Option<String>,
    ) -> Result<Response, DeviceError> {
        self.request(Request::Signed(signed), once).await
    }

    /// Whether traffic goes through a relay now, rather than directly.
    pub fn is_relayed(&self) -> bool {
        net::is_relayed(&self.connection)
    }

    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    pub fn close(&self) {
        self.connection.close(close::DONE.into(), b"");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}
