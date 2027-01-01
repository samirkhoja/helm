//! Agent Client Protocol (ACP) client for Helm.
//!
//! [`start`] spawns a harness agent as a child process, speaks ACP v1 over its
//! stdio, and turns the session into a stream of [`AgentOutput`]s carrying
//! normalized [`helm_core::ThreadEvent`]s. The returned future runs the
//! connection and must be driven by the caller's executor, which keeps this
//! crate independent of any UI framework or async runtime.

mod background;
mod connection;
mod learn;
pub mod log_file;
mod normalize;
mod process;

pub use connection::{
    AgentCommand, AgentHandle, AgentInfo, AgentOutput, AuthChoice, FileLink, ImageFile,
    McpServerSpec, Message, PendingPermission, SessionOrigin, SessionReady, SessionSetup, SignOut,
    Steered, provider_variable, sign_out, start,
};
pub use learn::{Learned, MAX_LEARNED_MODELS, learn_models, offered_commands};
pub use normalize::normalize_update;
pub use process::{AgentLaunch, STDERR_LOG_MAX_BYTES};
