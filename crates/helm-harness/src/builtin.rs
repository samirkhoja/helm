//! Built-in harness definitions.
//!
//! Launch commands follow the ACP registry
//! (`cdn.agentclientprotocol.com/registry/v1/latest/registry.json`). Packages
//! are not version-pinned here; Phase 2 installs pinned registry versions.

use std::path::PathBuf;

use crate::cli::{AdapterCli, Version};
use crate::harness::{Harness, LaunchKind};
use crate::install::BinaryTarget;

fn program(program: &str, args: &[&str]) -> LaunchKind {
    LaunchKind::Program {
        program: program.into(),
        args: strings(args),
    }
}

fn npx(package: &str, args: &[&str]) -> LaunchKind {
    LaunchKind::Npx {
        package: package.into(),
        args: strings(args),
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

/// The harnesses Helm knows out of the box, in picker order.
pub fn builtin_harnesses() -> Vec<Harness> {
    let mut harnesses = vec![
        Harness::new(
            "claude-acp",
            "Claude Code",
            "Anthropic's Claude Code, through its ACP adapter.",
            vec![
                program("claude-agent-acp", &[]),
                npx("@agentclientprotocol/claude-agent-acp", &[]),
            ],
        )
        .login_hint("Run `claude` in a terminal and sign in with `/login`.")
        .login(
            &["claude"],
            Some("Type /login, choose how to sign in, and follow the steps."),
        )
        .api_key_env("ANTHROPIC_API_KEY")
        .cli(AdapterCli {
            name: "Claude Code",
            program: "claude",
            variable: "CLAUDE_CODE_EXECUTABLE",
            minimum: Version(2, 1, 327),
            package: "@anthropic-ai/claude-agent-sdk",
            field: "claudeCodeVersion",
        }),
        Harness::new(
            "codex-acp",
            "Codex",
            "OpenAI's Codex, through its ACP adapter.",
            vec![
                program("codex-acp", &[]),
                npx("@agentclientprotocol/codex-acp", &[]),
            ],
        )
        .login_hint("Run `codex login` in a terminal.")
        .login(&["codex", "login"], None)
        .api_key_env("OPENAI_API_KEY"),
        Harness::new(
            "gemini",
            "Gemini CLI",
            "Google's Gemini CLI.",
            vec![
                program("gemini", &["--acp"]),
                npx("@google/gemini-cli", &["--acp"]),
            ],
        )
        .login_hint("Run `gemini` in a terminal and choose a sign-in method.")
        .login(
            &["gemini"],
            Some("Choose a sign-in method and follow the steps."),
        )
        .api_key_env("GEMINI_API_KEY"),
        Harness::new(
            "antigravity-acp",
            "Google Antigravity",
            "Google's AI coding agent. Helm downloads it on first use.",
            vec![LaunchKind::Download {
                version: "1.5.2".into(),
                targets: antigravity_1_5_2(),
            }],
        )
        .login_hint("Sign in with your Google account when Antigravity asks."),
        Harness::new(
            "github-copilot-cli",
            "GitHub Copilot",
            "GitHub Copilot CLI.",
            vec![
                program("copilot", &["--acp"]),
                npx("@github/copilot", &["--acp"]),
            ],
        )
        .login_hint("Run `copilot` in a terminal and sign in with `/login`.")
        .login(&["copilot"], Some("Type /login and follow the steps.")),
        Harness::new(
            "opencode",
            "OpenCode",
            "OpenCode, with any model provider.",
            vec![program("opencode", &["acp"])],
        )
        .login_hint("Run `opencode auth login` in a terminal.")
        .login(&["opencode", "auth", "login"], None),
        Harness::new(
            "goose",
            "goose",
            "Block's goose, with any model provider.",
            vec![program("goose", &["acp"])],
        )
        .login_hint("Run `goose configure` in a terminal.")
        .login(&["goose", "configure"], None),
        Harness::new(
            "cursor",
            "Cursor",
            "Cursor's agent CLI.",
            vec![program("cursor-agent", &["acp"])],
        )
        .login_hint("Run `cursor-agent login` in a terminal.")
        .login(&["cursor-agent", "login"], None),
        Harness::new(
            "kiro",
            "Kiro CLI",
            "AWS Kiro CLI.",
            vec![program("kiro-cli", &["acp"])],
        ),
    ];

    // Development builds ship the scripted fake agent next to the app binary.
    if let Some(fake) = sibling_program("fake-acp-agent") {
        harnesses.push(Harness::new(
            "fake",
            "Fake agent (dev)",
            "Scripted test agent from helm-testkit.",
            vec![LaunchKind::Path {
                program: fake,
                args: Vec::new(),
            }],
        ));
    }
    harnesses
}

/// Google Antigravity's ACP server 1.5.2, from the ACP registry.
fn antigravity_1_5_2() -> Vec<BinaryTarget> {
    let target =
        |platform: &str, archive: &str, cmd: &str, args: &[&str], sha256: &str| BinaryTarget {
            platform: platform.into(),
            archive: archive.into(),
            cmd: cmd.into(),
            args: strings(args),
            sha256: sha256.into(),
        };
    vec![
        target(
            "darwin-aarch64",
            "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-1.5.2-darwin-arm64.zip",
            "./agy_acp_server.par",
            &[],
            "123a16d5c40a8ac99e20f01a62b68dd860fd96b1c528dfb8eaa37ca8733d4845",
        ),
        target(
            "darwin-x86_64",
            "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-1.5.2-darwin-x86_64.zip",
            "./agy_acp_server.par",
            &[],
            "92addb5580577b5356d35484d72d1a113d9c5312ad766bcb304983aa8e3fbb06",
        ),
        target(
            "linux-x86_64",
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-1.5.2-linux-x86_64.zip",
            "./agy_acp_server.par",
            &["--uid="],
            "99dd8612450805011619d7b8447ce374c289e00549d8557f36790e1dd6256852",
        ),
        target(
            "linux-aarch64",
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-1.5.2-linux-arm64.zip",
            "./agy_acp_server.par",
            &["--uid="],
            "e729e05ef54ef0763e48900032466b47fa7c9939cde257f93ba49410ab577acb",
        ),
        target(
            "windows-x86_64",
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-1.5.2-windows-x86_64.zip",
            "./agy_acp_server.exe",
            &[],
            "5cbadd4f4df698572473d8890fc26ec2dc1724501f06e3a963941daec2bd21d6",
        ),
        target(
            "windows-aarch64",
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-1.5.2-windows-arm64.zip",
            "./agy_acp_server.exe",
            &[],
            "8a4b2ea8df2ffefae33309348752e9119d21a6d36090c0eb48631c2e8f5781ab",
        ),
    ]
}

fn sibling_program(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(name);
    candidate.exists().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::env::Environment;
    use crate::harness::Availability;
    use crate::install::{current_platform, safe_join};

    fn env_with_path(path: &str) -> Environment {
        let mut env = Environment::default();
        env.set("PATH", path);
        env
    }

    #[test]
    fn npx_harness_needs_node() {
        let claude = &builtin_harnesses()[0];
        let empty = env_with_path("");
        assert!(matches!(
            claude.availability(&empty),
            Availability::Missing { what, .. } if what.contains("npx")
        ));
    }

    #[test]
    fn npx_launch_builds_package_args() {
        let dir = std::env::temp_dir().join(format!("helm-harness-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let npx = dir.join("npx");
        std::fs::write(&npx, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&npx, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let env = env_with_path(dir.to_str().unwrap());
        let gemini = builtin_harnesses()
            .into_iter()
            .find(|h| h.id == "gemini")
            .unwrap();
        let launch = gemini.launch(&env, Path::new("/tmp")).unwrap();
        assert_eq!(launch.program, npx);
        assert_eq!(launch.args, vec!["-y", "@google/gemini-cli", "--acp"]);
        assert_eq!(launch.cwd, Path::new("/tmp"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn antigravity_installs_on_first_use() {
        let antigravity = builtin_harnesses()
            .into_iter()
            .find(|h| h.id == "antigravity-acp")
            .expect("built in");
        let root = tempfile::tempdir().unwrap();
        let mut env = env_with_path("");
        env.harness_dir = Some(root.path().to_path_buf());
        if current_platform().is_none() {
            return;
        }
        assert_eq!(
            antigravity.availability(&env),
            Availability::Installable {
                version: "1.5.2".into()
            }
        );

        // Once the program is in place, it launches from the install folder.
        let target = match &antigravity.launches[0] {
            LaunchKind::Download { targets, .. } => targets
                .iter()
                .find(|t| Some(t.platform.as_str()) == current_platform())
                .unwrap(),
            _ => unreachable!(),
        };
        let program = safe_join(&root.path().join("antigravity-acp/1.5.2"), &target.cmd).unwrap();
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "").unwrap();
        let launch = antigravity.launch(&env, Path::new("/tmp")).unwrap();
        assert_eq!(launch.program, program);
    }

    #[test]
    fn every_download_is_pinned_with_a_checksum() {
        for harness in builtin_harnesses() {
            for launch in &harness.launches {
                let LaunchKind::Download { targets, .. } = launch else {
                    continue;
                };
                assert!(!targets.is_empty());
                for target in targets {
                    assert_eq!(
                        target.sha256.len(),
                        64,
                        "{} {}",
                        harness.id,
                        target.platform
                    );
                    assert!(target.archive.starts_with("https://"));
                }
            }
        }
    }

    #[test]
    fn ids_are_unique() {
        let harnesses = builtin_harnesses();
        let mut ids: Vec<_> = harnesses.iter().map(|h| h.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), harnesses.len());
    }
}
