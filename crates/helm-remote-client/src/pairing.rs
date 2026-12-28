//! Pairing with a computer, and what the phone keeps of it.

use std::sync::{Arc, LazyLock};

use helm_remote::crypto::Secret;
use helm_remote::device::{self, DeviceError, PairedHost};
use helm_remote::net;
use helm_remote_proto::{Address, Bytes, DeviceInfo, HostInfo, Ticket};
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

/// The network's own threads, away from the app's.
pub(crate) static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("helm-remote")
        .enable_all()
        .build()
        .expect("a runtime")
});

/// Why something couldn't be done, in words to show.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    /// The computer can't be reached now. Nothing was done.
    #[error("{message}")]
    Offline { message: String },
    /// The connection went while something signed was on its way.
    #[error("{message}")]
    Uncertain { message: String },
    /// The human said no to Face ID.
    #[error("Cancelled")]
    Cancelled,
    /// What the phone showed isn't how it is anymore.
    #[error("{message}")]
    Changed { message: String },
    #[error("{message}")]
    Failed { message: String },
}

impl ClientError {
    pub(crate) fn failed(error: impl ToString) -> Self {
        Self::Failed {
            message: error.to_string(),
        }
    }
}

/// A computer this phone is paired with, as it's kept in the Keychain.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Computer {
    pub id: String,
    pub name: String,
    /// Holds the key shared with it: only for the Keychain.
    pub record: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: Bytes,
    key: Bytes,
    address: Address,
    name: String,
    helm_version: String,
}

impl Computer {
    pub(crate) fn from_host(host: &PairedHost) -> Self {
        let record = Record {
            id: Bytes::from(host.id),
            key: Bytes::from(*host.key.bytes()),
            address: host.address.clone(),
            name: host.info.name.clone(),
            helm_version: host.info.helm_version.clone(),
        };
        Self {
            id: record.id.hex(),
            name: host.info.name.clone(),
            record: serde_json::to_vec(&record).expect("plain data"),
        }
    }

    pub(crate) fn host(record: &[u8]) -> Option<PairedHost> {
        let record: Record = serde_json::from_slice(record).ok()?;
        Some(PairedHost {
            id: record.id.array()?,
            key: Secret::new(record.key.array()?),
            address: record.address,
            info: HostInfo {
                name: record.name,
                helm_version: record.helm_version,
            },
        })
    }
}

/// Reads a computer back from the Keychain; `None` when it doesn't parse.
#[uniffi::export]
pub fn read_computer(record: Vec<u8>) -> Option<Computer> {
    Some(Computer::from_host(&Computer::host(&record)?))
}

/// A new secret for this phone's end of its connections: only for the
/// Keychain.
#[uniffi::export]
pub fn new_identity() -> Vec<u8> {
    Secret::random().bytes().to_vec()
}

/// The name of the computer whose code this is, or why it isn't one.
#[uniffi::export]
pub fn check_code(code: String) -> Result<String, ClientError> {
    Ticket::decode(&code)
        .map(|ticket| ticket.name)
        .map_err(ClientError::failed)
}

/// Hears from [`pair`] while it waits.
#[uniffi::export(with_foreign)]
pub trait PairingListener: Send + Sync {
    /// The computer shows this number too, and waits for its human to
    /// confirm.
    fn confirm(&self, digits: String);
}

/// Pairs this phone with the computer that shows `code`. The keys are the
/// public halves of the phone's signing keys: P-256 as X9.63, and ML-DSA-65.
#[uniffi::export]
pub async fn pair(
    identity: Vec<u8>,
    code: String,
    phone_name: String,
    p256: Vec<u8>,
    mldsa: Vec<u8>,
    listener: Arc<dyn PairingListener>,
) -> Result<Computer, ClientError> {
    let ticket = Ticket::decode(&code).map_err(ClientError::failed)?;
    let identity = read_identity(&identity)?;
    let work = async move {
        let relay = net::relay_for(&ticket.address);
        let endpoint = net::bind(&identity, &relay, Vec::new())
            .await
            .map_err(ClientError::failed)?;
        let info = DeviceInfo {
            name: phone_name,
            p256: p256.into(),
            mldsa: mldsa.into(),
        };
        let paired =
            device::pair(&endpoint, &ticket, &info, |digits| listener.confirm(digits)).await;
        endpoint.close().await;
        paired
            .map(|host| Computer::from_host(&host))
            .map_err(|error| match error {
                DeviceError::Unreachable(_) => ClientError::Offline {
                    message: error.to_string(),
                },
                error => ClientError::failed(error),
            })
    };
    RUNTIME.spawn(work).await.map_err(ClientError::failed)?
}

pub(crate) fn read_identity(identity: &[u8]) -> Result<Secret, ClientError> {
    identity
        .try_into()
        .map(Secret::new)
        .map_err(|_| ClientError::failed("This phone's key is damaged. Pair it again."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_reads_back_from_the_keychain() {
        let host = PairedHost {
            id: [3; 32],
            key: Secret::new([4; 32]),
            address: Address {
                relay: Some("https://relay.example".into()),
                direct: vec!["192.0.2.1:5".parse().unwrap()],
                public: false,
            },
            info: HostInfo {
                name: "Studio".into(),
                helm_version: "0.2.3".into(),
            },
        };
        let computer = Computer::from_host(&host);
        assert_eq!(
            read_computer(computer.record.clone()),
            Some(computer.clone())
        );
        let read = Computer::host(&computer.record).unwrap();
        assert_eq!(read.key.bytes(), host.key.bytes());
        assert_eq!(read.address, host.address);
        assert_eq!(read_computer(b"{}".to_vec()), None);
    }
}
