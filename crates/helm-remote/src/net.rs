//! Endpoints and framing: everything both sides share on the network.

use std::sync::Arc;
use std::time::Duration;

use helm_remote_proto::{Address, FrameError, decode_body, encode_frame, frame_length};
use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};
use iroh::endpoint::{
    Connection, QuicTransportConfig, RecvStream, SendStream, default_relay_mode, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use rustls::NamedGroup;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::crypto::{Channel, Secret};

/// The key exchange every connection between a host and a device uses: X25519
/// with ML-KEM-768, so recorded traffic stays closed to a later quantum
/// computer.
pub const KEY_EXCHANGE: NamedGroup = NamedGroup::X25519MLKEM768;

const EXPORTER_LABEL: &[u8] = b"EXPORTER-helm-remote-v1";

/// How long a connection lives without hearing from the other side. A phone
/// that locks or loses its network goes quiet.
const IDLE: Duration = Duration::from_secs(15);

/// Why a connection was closed, as QUIC application error codes.
pub mod close {
    /// The app is done with it.
    pub const DONE: u32 = 0;
    /// The key exchange isn't post-quantum.
    pub const KEY_EXCHANGE: u32 = 1;
    /// The device isn't paired (anymore), or didn't prove that it is.
    pub const NOT_PAIRED: u32 = 2;
    /// It said something the protocol doesn't allow.
    pub const PROTOCOL: u32 = 3;
    /// The same device connected again.
    pub const REPLACED: u32 = 4;
    /// Remote access was turned off, or Helm quit.
    pub const SHUTDOWN: u32 = 5;
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("couldn't open a network socket: {0}")]
    Bind(String),
    #[error("not a valid relay address: {0}")]
    Relay(String),
    #[error("not a valid computer id")]
    EndpointId,
    #[error("couldn't connect: {0}")]
    Connect(String),
    #[error("the connection's key exchange isn't post-quantum ({0})")]
    KeyExchange(String),
    #[error("the connection was lost: {0}")]
    Lost(String),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// Which relay carries traffic the networks won't let through directly.
/// Relays see who talks to whom and how much, never what.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Relay {
    /// The public relays iroh's makers run, and their lookup service, which
    /// tells which relay an endpoint id is at.
    #[default]
    Public,
    /// One the human runs. Nothing is published anywhere: the device learns
    /// the relay from the pairing code.
    Own(String),
    /// None: only direct connections, on the same network.
    Off,
}

/// The TLS both sides use. The hybrid comes first; the rest are for the
/// relays' own TLS, some of which don't have it. [`check_key_exchange`]
/// then refuses anything else between the host and a device.
fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
        aws_lc_rs::kx_group::SECP256R1,
    ];
    Arc::new(provider)
}

/// Opens an endpoint. `alpns` are what it accepts; a device accepts nothing.
pub async fn bind(
    secret: &Secret,
    relay: &Relay,
    alpns: Vec<Vec<u8>>,
) -> Result<Endpoint, NetError> {
    bind_with(secret, relay, alpns, provider()).await
}

async fn bind_with(
    secret: &Secret,
    relay: &Relay,
    alpns: Vec<Vec<u8>>,
    provider: Arc<CryptoProvider>,
) -> Result<Endpoint, NetError> {
    let hosting = !alpns.is_empty();
    let transport = QuicTransportConfig::builder()
        .max_idle_timeout(Some(IDLE.try_into().expect("a short timeout")))
        .build();
    let mut builder = Endpoint::builder(presets::Empty)
        .crypto_provider(provider)
        .secret_key(SecretKey::from_bytes(secret.bytes()))
        .transport_config(transport)
        // No resumed sessions: each connection runs its own key exchange.
        .max_tls_tickets(0)
        .alpns(alpns);
    builder = match relay {
        Relay::Public => {
            // Only the host is ever looked up.
            if hosting {
                builder = builder.address_lookup(PkarrPublisher::n0_dns());
            }
            builder
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns())
                .relay_mode(default_relay_mode())
        }
        Relay::Own(url) => builder.relay_mode(RelayMode::custom([relay_url(url)?])),
        Relay::Off => builder.relay_mode(RelayMode::Disabled),
    };
    builder
        .bind()
        .await
        .map_err(|error| NetError::Bind(error.to_string()))
}

/// Reads a relay's address, which has to be `https`.
pub fn relay_url(url: &str) -> Result<RelayUrl, NetError> {
    let parsed: RelayUrl = url
        .trim()
        .parse()
        .map_err(|_| NetError::Relay(url.to_string()))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none_or(str::is_empty) {
        return Err(NetError::Relay(url.to_string()));
    }
    Ok(parsed)
}

/// Where `endpoint`, which uses `relay`, can be reached now.
pub fn address(endpoint: &Endpoint, relay: &Relay) -> Address {
    let addr = endpoint.addr();
    let connected = addr.relay_urls().next().map(|url| url.to_string());
    Address {
        relay: match relay {
            // Known even before it's connected to.
            Relay::Own(url) => Some(url.clone()),
            Relay::Public | Relay::Off => connected,
        },
        direct: addr.ip_addrs().copied().collect(),
        public: *relay == Relay::Public,
    }
}

/// The relay a device has to use for a host at `address`.
pub fn relay_for(address: &Address) -> Relay {
    match &address.relay {
        _ if address.public => Relay::Public,
        Some(url) => Relay::Own(url.clone()),
        None => Relay::Off,
    }
}

/// What to dial for the host with this id. An address that doesn't parse is
/// left out: the id is what counts.
pub fn dial_address(host: &[u8; 32], address: &Address) -> Result<EndpointAddr, NetError> {
    let id = EndpointId::from_bytes(host).map_err(|_| NetError::EndpointId)?;
    let relay = address
        .relay
        .as_deref()
        .and_then(|url| relay_url(url).ok())
        .map(TransportAddr::Relay);
    let direct = address.direct.iter().copied().map(TransportAddr::Ip);
    Ok(EndpointAddr::from_parts(
        id,
        relay.into_iter().chain(direct),
    ))
}

/// Refuses a connection without the post-quantum key exchange. Both sides
/// call this before they send or read anything.
pub fn check_key_exchange(connection: &Connection) -> Result<(), NetError> {
    let group = connection
        .handshake_data()
        .and_then(|data| data.downcast::<noq::crypto::rustls::HandshakeData>().ok())
        .and_then(|data| data.negotiated_key_exchange_group);
    if group == Some(KEY_EXCHANGE) {
        return Ok(());
    }
    connection.close(
        close::KEY_EXCHANGE.into(),
        b"post-quantum key exchange required",
    );
    Err(NetError::KeyExchange(match group {
        Some(group) => format!("{group:?}"),
        None => "unknown".into(),
    }))
}

/// Which end of a connection this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Host,
    Device,
}

/// What proofs on `connection` are bound to.
pub fn channel(
    endpoint: &Endpoint,
    connection: &Connection,
    end: End,
) -> Result<Channel, NetError> {
    let mut exporter = [0; 32];
    connection
        .export_keying_material(&mut exporter, EXPORTER_LABEL, b"")
        .map_err(|error| NetError::Lost(format!("{error:?}")))?;
    let (here, there) = (
        *endpoint.id().as_bytes(),
        *connection.remote_id().as_bytes(),
    );
    let (host, device) = match end {
        End::Host => (here, there),
        End::Device => (there, here),
    };
    Ok(Channel {
        exporter,
        host,
        device,
    })
}

/// Whether traffic goes through a relay now, rather than directly.
pub fn is_relayed(connection: &Connection) -> bool {
    connection
        .paths()
        .iter()
        .find(|path| path.is_selected())
        .is_some_and(|path| path.is_relay())
}

pub async fn write_frame<T: Serialize>(send: &mut SendStream, message: &T) -> Result<(), NetError> {
    let frame = encode_frame(message)?;
    send.write_all(&frame)
        .await
        .map_err(|error| NetError::Lost(error.to_string()))
}

/// The next message, or `None` once the other side finished the stream.
pub async fn read_frame<T: DeserializeOwned>(
    recv: &mut RecvStream,
    limit: usize,
) -> Result<Option<T>, NetError> {
    let lost = |error: String| NetError::Lost(error);
    let mut header = [0; 4];
    let mut read = 0;
    while read < header.len() {
        match recv.read(&mut header[read..]).await {
            Ok(Some(more)) => read += more,
            Ok(None) if read == 0 => return Ok(None),
            Ok(None) => return Err(lost("it ended mid-message".into())),
            Err(error) => return Err(lost(error.to_string())),
        }
    }
    let length = frame_length(header, limit)?;
    // Grows as the body arrives: a length alone doesn't get memory.
    let mut body = Vec::with_capacity(length.min(64 * 1024));
    let mut chunk = vec![0; 16 * 1024];
    while body.len() < length {
        let want = chunk.len().min(length - body.len());
        match recv.read(&mut chunk[..want]).await {
            Ok(Some(more)) => body.extend_from_slice(&chunk[..more]),
            Ok(None) => return Err(lost("it ended mid-message".into())),
            Err(error) => return Err(lost(error.to_string())),
        }
    }
    Ok(Some(decode_body(&body)?))
}

#[cfg(test)]
mod tests {
    use iroh::endpoint::ConnectionError;
    use tokio::time::timeout;

    use super::*;

    const ALPN: &[u8] = b"helm/test/1";
    const TRIES: usize = 5;

    fn only(group: &'static dyn rustls::crypto::SupportedKxGroup) -> Arc<CryptoProvider> {
        let mut provider = aws_lc_rs::default_provider();
        provider.kx_groups = vec![group];
        Arc::new(provider)
    }

    async fn connected(
        device: Arc<CryptoProvider>,
    ) -> (Endpoint, Connection, Endpoint, Connection) {
        let host = bind(&Secret::random(), &Relay::Off, vec![ALPN.to_vec()])
            .await
            .unwrap();
        let device = bind_with(&Secret::random(), &Relay::Off, vec![], device)
            .await
            .unwrap();
        let to = dial_address(host.id().as_bytes(), &address(&host, &Relay::Off)).unwrap();
        // A busy machine can lose a handshake, so it gets a few tries.
        for _ in 0..TRIES {
            let both = async {
                tokio::join!(
                    async { host.accept().await?.accept().ok()?.await.ok() },
                    async { device.connect(to.clone(), ALPN).await.ok() }
                )
            };
            if let Ok((Some(accepted), Some(dialled))) =
                timeout(Duration::from_secs(10), both).await
            {
                return (host, accepted, device, dialled);
            }
        }
        panic!("the two never connected");
    }

    #[tokio::test]
    async fn connections_use_the_post_quantum_exchange_and_share_a_channel() {
        let (host, accepted, device, dialled) = connected(provider()).await;
        check_key_exchange(&accepted).unwrap();
        check_key_exchange(&dialled).unwrap();
        let ours = channel(&host, &accepted, End::Host).unwrap();
        let theirs = channel(&device, &dialled, End::Device).unwrap();
        assert_eq!(ours.exporter, theirs.exporter);
        assert_eq!((ours.host, ours.device), (theirs.host, theirs.device));
        assert_ne!(ours.exporter, [0; 32]);
        assert!(!is_relayed(&dialled));
    }

    #[tokio::test]
    async fn a_classical_key_exchange_is_refused() {
        for _ in 0..TRIES {
            let (_host, accepted, _device, dialled) =
                connected(only(aws_lc_rs::kx_group::X25519)).await;
            assert!(matches!(
                check_key_exchange(&accepted),
                Err(NetError::KeyExchange(_))
            ));
            // It says why in one packet. When that's lost, all the device
            // hears is that the host doesn't know the connection.
            let reason = dialled.closed().await;
            if reason != ConnectionError::Reset {
                assert!(format!("{reason:?}").contains("post-quantum"), "{reason:?}");
                return;
            }
        }
        panic!("the device never heard why");
    }

    #[tokio::test]
    async fn frames_cross_and_long_ones_are_refused_unread() {
        let (_host, accepted, _device, dialled) = connected(provider()).await;
        let (mut send, _recv) = dialled.open_bi().await.unwrap();
        let long = "x".repeat(100_000);
        write_frame(&mut send, &"hello").await.unwrap();
        write_frame(&mut send, &long).await.unwrap();
        write_frame(&mut send, &long).await.unwrap();
        send.finish().unwrap();
        let (_send, mut recv) = accepted.accept_bi().await.unwrap();
        assert_eq!(
            read_frame::<String>(&mut recv, 200_000).await.unwrap(),
            Some("hello".into())
        );
        assert_eq!(
            read_frame::<String>(&mut recv, 200_000).await.unwrap(),
            Some(long)
        );
        assert!(matches!(
            read_frame::<String>(&mut recv, 1000).await,
            Err(NetError::Frame(FrameError::TooLong(_)))
        ));
    }

    #[test]
    fn relays_are_https_addresses() {
        assert!(relay_url(" https://relay.example ").is_ok());
        for bad in ["", "relay.example", "http://relay.example", "file:///etc"] {
            assert!(relay_url(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_device_uses_the_relay_its_host_uses() {
        let host = bind(&Secret::random(), &Relay::Off, vec![b"a".to_vec()])
            .await
            .unwrap();
        let own = Relay::Own("https://relay.example".into());
        for relay in [Relay::Public, own, Relay::Off] {
            assert_eq!(relay_for(&address(&host, &relay)), relay);
        }
    }

    #[test]
    fn an_address_that_does_not_parse_is_left_out() {
        let host = SecretKey::generate().public();
        let address = Address {
            relay: Some("not a url".into()),
            direct: vec!["192.0.2.1:4000".parse().unwrap()],
            public: false,
        };
        let dial = dial_address(host.as_bytes(), &address).unwrap();
        assert_eq!(dial.relay_urls().count(), 0);
        assert_eq!(dial.ip_addrs().count(), 1);
    }
}
