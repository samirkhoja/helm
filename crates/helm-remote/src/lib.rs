//! Remote access to Helm: a peer-to-peer connection between the computer
//! Helm runs on (the host) and a phone paired with it (the device).
//!
//! - [`net`]: endpoints and framing over [iroh](https://docs.rs/iroh) (QUIC,
//!   dialled by public key, direct where the networks allow it and through a
//!   relay that only sees ciphertext where they don't). Both sides close a
//!   connection whose key exchange isn't the post-quantum hybrid.
//! - [`crypto`]: the proofs both sides make while pairing and connecting,
//!   and the check of the human's signatures.
//! - [`sync`]: how a thread's transcript reaches the device and stays
//!   current.
//! - [`host`]: the computer's side: who may connect, and what they ask for.
//! - [`device`]: the phone's side: pairing, connecting and asking.
//!
//! See `docs/design/remote.md` for the threat model.

pub mod crypto;
pub mod device;
#[cfg(feature = "host")]
pub mod host;
pub mod net;
pub mod sync;

pub use helm_remote_proto as proto;
