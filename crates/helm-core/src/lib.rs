//! Helm's domain model.
//!
//! This crate is deliberately free of I/O, async runtimes, UI and protocol
//! types. Agent protocols (ACP v1/v2, …) are normalized into [`ThreadEvent`]s,
//! and a [`Transcript`] folds those events into the items a thread view renders
//! and the store persists.

mod event;
mod ids;
pub mod swarm;
mod transcript;

pub use event::*;
pub use ids::*;
pub use transcript::*;
