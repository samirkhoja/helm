//! `helm mcp-bridge` without the app, so tests can use the real bridge.

fn main() {
    std::process::exit(helm_mcp::bridge::run());
}
