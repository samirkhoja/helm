//! A harness and the ways it can be launched.

use std::path::{Path, PathBuf};

use helm_acp::AgentLaunch;

use crate::cli::AdapterCli;
use crate::env::{Environment, find_program};
use crate::install::{self, BinaryTarget, current_platform, safe_join};

/// One way to run an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchKind {
    /// A program found on PATH (the user's own install).
    Program { program: String, args: Vec<String> },
    /// An npm package run with `npx` (needs Node.js).
    Npx { package: String, args: Vec<String> },
    /// A Python package run with `uvx` (needs uv).
    Uvx { package: String, args: Vec<String> },
    /// An absolute program path (development and custom harnesses).
    Path { program: PathBuf, args: Vec<String> },
    /// A binary Helm downloads on first use, pinned to one version and
    /// checked against its SHA-256.
    Download {
        version: String,
        targets: Vec<BinaryTarget>,
    },
}

/// Where a harness's definition came from.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum HarnessSource {
    /// Helm's own table.
    #[default]
    BuiltIn,
    /// The ACP registry, at this version.
    Registry { version: String },
    /// The user's `harnesses.json`.
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Harness {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Ways to launch it, best first: the first that's ready is used.
    pub launches: Vec<LaunchKind>,
    /// Extra environment for the agent (from the registry or the user).
    pub env: Vec<(String, String)>,
    /// How to sign in when the agent reports that authentication is required.
    pub login_hint: Option<String>,
    /// The agent's own login command (a program on PATH and its args), which
    /// Helm can run in its sign-in terminal.
    pub login_command: Option<Vec<String>>,
    /// What to do once that command is running (shown beside it).
    pub login_note: Option<String>,
    /// The environment variable an API key for this agent goes in.
    pub api_key_env: Option<String>,
    /// The agent behind it, when this is an adapter (see [`crate::cli`]).
    pub cli: Option<AdapterCli>,
    pub source: HarnessSource,
    pub website: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Ready,
    /// A runtime (`npx`, `uvx`) or the program itself is not on PATH.
    Missing {
        what: String,
        hint: String,
    },
    /// Not installed yet; Helm downloads it on first use.
    Installable {
        version: String,
    },
}

impl Availability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Availability::Ready)
    }
}

impl Harness {
    pub fn new(id: &str, name: &str, description: &str, launches: Vec<LaunchKind>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            launches,
            env: Vec::new(),
            login_hint: None,
            login_command: None,
            login_note: None,
            api_key_env: None,
            cli: None,
            source: HarnessSource::BuiltIn,
            website: None,
        }
    }

    pub fn login_hint(mut self, hint: &str) -> Self {
        self.login_hint = Some(hint.into());
        self
    }

    /// The login command Helm can run for this agent, and what to do in it.
    pub fn login(mut self, command: &[&str], note: Option<&str>) -> Self {
        self.login_command = Some(command.iter().map(|part| part.to_string()).collect());
        self.login_note = note.map(str::to_string);
        self
    }

    pub fn api_key_env(mut self, name: &str) -> Self {
        self.api_key_env = Some(name.into());
        self
    }

    pub fn cli(mut self, cli: AdapterCli) -> Self {
        self.cli = Some(cli);
        self
    }

    /// A stand-in for a harness Helm no longer knows (a saved thread's agent
    /// that was removed). Starting it reports that it is unavailable.
    pub fn unknown(id: &str) -> Self {
        Self::new(id, id, "This agent is no longer configured.", Vec::new())
    }

    /// The pinned version Helm downloads, if it can download this harness.
    pub fn download_version(&self) -> Option<&str> {
        self.launches.iter().find_map(|launch| match launch {
            LaunchKind::Download { version, targets } if platform_target(targets).is_some() => {
                Some(version.as_str())
            }
            _ => None,
        })
    }

    pub fn availability(&self, env: &Environment) -> Availability {
        match self.resolve_program(env) {
            Ok(_) => Availability::Ready,
            Err(missing) => missing,
        }
    }

    /// Builds the launch for a session rooted at `cwd`.
    pub fn launch(&self, env: &Environment, cwd: &Path) -> Result<AgentLaunch, Availability> {
        let (program, args) = self.resolve_program(env)?;
        let mut vars = env.vars.clone();
        for (key, value) in &self.env {
            match vars.iter_mut().find(|(existing, _)| existing == key) {
                Some((_, existing)) => *existing = value.clone(),
                None => vars.push((key.clone(), value.clone())),
            }
        }
        Ok(AgentLaunch {
            program,
            args,
            env: vars,
            cwd: cwd.to_path_buf(),
            stderr_log: None,
        })
    }

    /// The agent's own login command, ready to run: its program found on
    /// PATH (or as given, when absolute) and its arguments.
    pub fn login_program(&self, env: &Environment) -> Result<(PathBuf, Vec<String>), String> {
        let command = self
            .login_command
            .as_deref()
            .filter(|command| !command.is_empty())
            .ok_or_else(|| format!("Helm doesn't know how to sign in to {}.", self.name))?;
        let program = find_program(&command[0], env.path()).ok_or_else(|| {
            format!(
                "`{}` isn't installed, so Helm can't run {}'s sign-in.",
                command[0], self.name
            )
        })?;
        Ok((program, command[1..].to_vec()))
    }

    /// Downloads and installs the harness's pinned binary. Blocking.
    pub fn install(&self, env: &Environment) -> Result<PathBuf, String> {
        let (target, dir) = self.download_target(env).map_err(|missing| match missing {
            Availability::Missing { hint, .. } => hint,
            other => format!("{other:?}"),
        })?;
        tracing::info!(harness = %self.id, archive = %target.archive, "installing agent");
        install::install(target, &dir)
    }

    /// Versions of this harness Helm downloaded earlier, other than the
    /// current one (an update is available when the registry moved on).
    pub fn installed_versions(&self, env: &Environment) -> Vec<String> {
        let Some(root) = env.harness_dir.as_ref() else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(root.join(&self.id)) else {
            return Vec::new();
        };
        let mut versions: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| !name.starts_with('.'))
            .collect();
        versions.sort();
        versions
    }

    /// The build for this machine and the folder it installs into.
    fn download_target(&self, env: &Environment) -> Result<(&BinaryTarget, PathBuf), Availability> {
        let Some((version, targets)) = self.launches.iter().find_map(|launch| match launch {
            LaunchKind::Download { version, targets } => Some((version, targets)),
            _ => None,
        }) else {
            return Err(Availability::Missing {
                what: self.name.clone(),
                hint: "This agent is not installed by Helm.".into(),
            });
        };
        let platform = current_platform().unwrap_or("unknown");
        let target = platform_target(targets).ok_or_else(|| Availability::Missing {
            what: format!("a {} build for {platform}", self.name),
            hint: format!("{} is not published for this platform.", self.name),
        })?;
        let root = env
            .harness_dir
            .clone()
            .ok_or_else(|| Availability::Missing {
                what: "a folder for downloaded agents".into(),
                hint: "Helm could not find its data folder.".into(),
            })?;
        Ok((target, root.join(&self.id).join(version)))
    }

    /// The first launch that's ready; otherwise the most helpful reason why
    /// none is (an install Helm can do beats a missing runtime).
    fn resolve_program(&self, env: &Environment) -> Result<(PathBuf, Vec<String>), Availability> {
        let mut installable = None;
        let mut missing = None;
        for launch in &self.launches {
            match self.resolve_one(launch, env) {
                Ok(found) => return Ok(found),
                Err(reason @ Availability::Installable { .. }) => {
                    installable.get_or_insert(reason);
                }
                // The last fallback (often "install Node.js") is the most
                // useful thing to tell the user.
                Err(reason) => missing = Some(reason),
            }
        }
        Err(installable
            .or(missing)
            .unwrap_or_else(|| Availability::Missing {
                what: self.name.clone(),
                hint: format!(
                    "Helm can't start {} on its own. Install it yourself and add it to \
                 harnesses.json.",
                    self.name
                ),
            }))
    }

    pub(crate) fn resolve_one(
        &self,
        launch: &LaunchKind,
        env: &Environment,
    ) -> Result<(PathBuf, Vec<String>), Availability> {
        let path = env.path();
        match launch {
            LaunchKind::Program { program, args } => find_program(program, path)
                .map(|found| (found, args.clone()))
                .ok_or_else(|| Availability::Missing {
                    what: program.clone(),
                    hint: format!(
                        "Install {} and make sure `{program}` is on your PATH.",
                        self.name
                    ),
                }),
            LaunchKind::Npx { package, args } => {
                let npx = find_program("npx", path).ok_or_else(|| Availability::Missing {
                    what: "Node.js (npx)".into(),
                    hint: "Install Node.js 18 or later so Helm can run this agent with npx.".into(),
                })?;
                let mut full = vec!["-y".to_string(), package.clone()];
                full.extend(args.iter().cloned());
                Ok((npx, full))
            }
            LaunchKind::Uvx { package, args } => {
                let uvx = find_program("uvx", path).ok_or_else(|| Availability::Missing {
                    what: "uv (uvx)".into(),
                    hint: "Install uv (docs.astral.sh/uv) so Helm can run this agent with uvx."
                        .into(),
                })?;
                let mut full = vec![package.clone()];
                full.extend(args.iter().cloned());
                Ok((uvx, full))
            }
            LaunchKind::Path { program, args } => {
                if program.is_file() {
                    Ok((program.clone(), args.clone()))
                } else {
                    Err(Availability::Missing {
                        what: program.display().to_string(),
                        hint: "The configured agent program does not exist.".into(),
                    })
                }
            }
            LaunchKind::Download { version, .. } => {
                let (target, dir) = self.download_target(env)?;
                let program =
                    safe_join(&dir, &target.cmd).map_err(|error| Availability::Missing {
                        what: target.cmd.clone(),
                        hint: error,
                    })?;
                if program.is_file() {
                    Ok((program, target.args.clone()))
                } else {
                    Err(Availability::Installable {
                        version: version.clone(),
                    })
                }
            }
        }
    }
}

/// The build for this machine, if one exists and carries a checksum.
fn platform_target(targets: &[BinaryTarget]) -> Option<&BinaryTarget> {
    let platform = current_platform()?;
    targets
        .iter()
        .find(|target| target.platform == platform && target.sha256.len() == 64)
}
