//! What Helm on a computer (the host) and a paired phone (the device) say to
//! each other.
//!
//! This crate is only types, their wire form and the bytes that proofs and
//! signatures cover. It does no I/O and no cryptography; `helm-remote` does
//! both, and the phone's app reaches these types through
//! `helm-remote-client`.
//!
//! Two protocols, each its own ALPN:
//!
//! - [`PAIR_ALPN`]: the device proves it saw the pairing code
//!   ([`PairHello`]), the host proves it made it, and the human confirms on
//!   the host ([`PairReply`]).
//! - [`REMOTE_ALPN`]: both prove they hold the key made while pairing
//!   ([`Hello`], [`HelloReply`]). Then the device sends [`ClientFrame`]s and
//!   the host answers each with a [`ServerFrame`], and sends [`Push`]es on a
//!   stream of its own.
//!
//! Every message is a frame: its length as a big-endian `u32`, then JSON.

mod action;
mod board;
mod bytes;
mod frame;
mod message;
mod pair;
mod state;

pub use action::*;
pub use board::*;
pub use bytes::Bytes;
pub use frame::*;
pub use message::*;
pub use pair::*;
pub use state::*;

/// Goes up when either side would misread the other. Both sides must match.
pub const PROTOCOL_VERSION: u32 = 1;

/// The ALPN a new device pairs with.
pub const PAIR_ALPN: &[u8] = b"helm/pair/1";

/// The ALPN paired devices connect with.
pub const REMOTE_ALPN: &[u8] = b"helm/remote/1";
