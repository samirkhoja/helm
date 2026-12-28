//! Harness discovery and launch.
//!
//! A *harness* is an agent program that speaks ACP (Claude Code via its ACP
//! adapter, Codex, Gemini CLI, opencode, …). This crate knows the built-in
//! harnesses, resolves the user's login-shell environment so a GUI-launched
//! Helm finds the same tools as their terminal, and turns a harness into a
//! concrete [`helm_acp::AgentLaunch`].
//!
//! The [`Catalog`] combines the built-ins with the ACP registry (pinned
//! packages and verified binaries) and the user's own `harnesses.json`.

mod builtin;
mod catalog;
mod cli;
mod env;
mod harness;
mod install;
mod registry;

#[cfg(test)]
mod tests;

pub use builtin::builtin_harnesses;
pub use catalog::{
    Catalog, HarnessOverride, HarnessPrefs, OVERRIDES_TEMPLATE, load_overrides, overrides_path,
    parse_overrides, prepare_overrides_file,
};
pub use cli::{AdapterCli, Cli, Version};
pub use env::{Environment, find_program, resolve_login_shell_env};
pub use harness::{Availability, Harness, HarnessSource, LaunchKind};
pub use install::{BinaryTarget, current_platform};
pub use registry::{
    CachedRegistry, FetchOutcome, REGISTRY_URL, RegistryCache, RegistryEntry, parse,
};
