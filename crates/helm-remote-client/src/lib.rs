//! The core of Helm's iPhone app.
//!
//! It keeps the connection to one computer ([`HelmClient`]), holds what the
//! phone has of its projects and threads, folds a thread's events with the
//! same reducer the computer uses, and turns all of it into plain values for
//! SwiftUI to draw. Swift keeps what has to stay on the phone's side: the
//! Keychain, and the Secure Enclave keys behind [`Signer`].

uniffi::setup_scaffolding!("helm");

mod board;
mod client;
mod diff;
mod markdown;
mod pairing;
mod view;

pub use board::*;
pub use client::*;
pub use diff::*;
pub use markdown::*;
pub use pairing::*;
pub use view::*;
