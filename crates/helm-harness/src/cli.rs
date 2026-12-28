//! The command-line agent an adapter runs.
//!
//! Some agents speak ACP through an adapter that brings its own copy of the
//! agent, only as new as the adapter. The user's own install is often newer:
//! it updates itself, and npm can be told to hold back new releases. A newer
//! one knows newer models, so the adapter is pointed at it then.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use helm_acp::AgentLaunch;

use crate::env::{Environment, find_program};
use crate::harness::{Harness, LaunchKind};

/// How long a program has to say its version.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// What Helm knows about the agent behind an adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdapterCli {
    /// What people call it.
    pub name: &'static str,
    /// The user's own, on PATH.
    pub program: &'static str,
    /// The variable that points the adapter at another copy.
    pub variable: &'static str,
    /// The oldest one the adapter works with.
    pub minimum: Version,
    /// The npm package that brings the adapter's own copy, and the field of
    /// its `package.json` that says which version that is.
    pub package: &'static str,
    pub field: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl Version {
    /// The first version in a text such as `2.1.358 (Claude Code)`.
    fn find(text: &str) -> Option<Self> {
        text.split_whitespace().find_map(|word| {
            let mut parts = word.trim_start_matches('v').split('.');
            let mut next = |last: bool| {
                let part = parts.next()?;
                // `358-beta.1` is a 358.
                let part = if last { part.split('-').next()? } else { part };
                part.parse().ok()
            };
            Some(Self(next(false)?, next(false)?, next(true)?))
        })
    }
}

/// The copy an adapter runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cli {
    pub name: &'static str,
    /// `None` when it isn't known, such as before npm fetched the adapter.
    pub version: Option<Version>,
    /// The user's own, when it's that one.
    pub own: Option<PathBuf>,
    variable: &'static str,
}

impl Cli {
    /// Points the adapter at it, unless it's the adapter's own.
    pub fn give(&self, launch: &mut AgentLaunch) {
        let Some(own) = &self.own else { return };
        launch.env.retain(|(key, _)| key != self.variable);
        let own = own.to_string_lossy().into_owned();
        launch.env.push((self.variable.to_string(), own));
    }
}

impl fmt::Display for Cli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)?;
        self.version
            .map_or(Ok(()), |version| write!(f, " {version}"))
    }
}

impl Harness {
    /// Which copy of the agent its adapter should run. `None` for an agent
    /// without an adapter. Blocks: it looks at the disk, and asks a program
    /// it hasn't seen before for its version.
    pub fn find_cli(&self, env: &Environment) -> Option<Cli> {
        let cli = self.cli?;
        let found = |version, own| {
            Some(Cli {
                name: cli.name,
                version,
                own,
                variable: cli.variable,
            })
        };
        // The user chose one in harnesses.json, or for everything they run.
        let chosen = self
            .env
            .iter()
            .find(|(key, _)| key == cli.variable)
            .map(|(_, value)| value.as_str())
            .or_else(|| env.get(cli.variable))
            .filter(|value| !value.is_empty());
        if let Some(chosen) = chosen {
            let path = PathBuf::from(chosen);
            return found(version_of(&path, env), Some(path));
        }
        let bundled = self.bundled_version(&cli, env);
        let own = find_program(cli.program, env.path())
            .and_then(|path| Some((version_of(&path, env)?, path)));
        match own {
            Some((version, path)) if is_better(version, bundled, cli.minimum) => {
                found(Some(version), Some(path))
            }
            _ => found(bundled, None),
        }
    }

    /// The version of the copy that comes with the adapter.
    fn bundled_version(&self, cli: &AdapterCli, env: &Environment) -> Option<Version> {
        let launch = self
            .launches
            .iter()
            .find(|launch| self.resolve_one(launch, env).is_ok())?;
        if let LaunchKind::Npx { package, .. } = launch {
            return npx_folder(package, env)
                .and_then(|folder| packaged_version(&folder.join("node_modules"), cli));
        }
        let (program, _) = self.resolve_one(launch, env).ok()?;
        let program = program.canonicalize().ok()?;
        // Installed with npm: among the packages of a folder around it.
        program
            .ancestors()
            .find_map(|folder| packaged_version(&folder.join("node_modules"), cli))
            // Or the standalone build, with the agent next to it.
            .or_else(|| {
                let beside = program.parent()?.join(cli.program);
                version_of(&beside, env)
            })
    }
}

/// Whether the user's own copy is the one to run: newer than the adapter's,
/// and one the adapter works with. A new major version may not be.
fn is_better(own: Version, bundled: Option<Version>, minimum: Version) -> bool {
    own >= minimum
        && own.0 == bundled.unwrap_or(minimum).0
        && bundled.is_none_or(|bundled| own > bundled)
}

/// Where npx keeps what it fetched for `package`.
fn npx_folder(package: &str, env: &Environment) -> Option<PathBuf> {
    let set = |key: &str| env.get(key).filter(|value| !value.is_empty());
    let cache = set("npm_config_cache")
        .or_else(|| set("NPM_CONFIG_CACHE"))
        .map(PathBuf::from)
        .or_else(|| {
            if cfg!(windows) {
                set("LOCALAPPDATA").map(|folder| Path::new(folder).join("npm-cache"))
            } else {
                set("HOME").map(|folder| Path::new(folder).join(".npm"))
            }
        })?;
    std::fs::read_dir(cache.join("_npx"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|folder| {
            read_json(&folder.join("package.json")).is_some_and(|json| {
                json["_npx"]["packages"]
                    .as_array()
                    .is_some_and(|packages| packages.len() == 1 && packages[0] == package)
            })
        })
}

fn packaged_version(packages: &Path, cli: &AdapterCli) -> Option<Version> {
    let json = read_json(&packages.join(cli.package).join("package.json"))?;
    Version::find(json[cli.field].as_str()?)
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// What a program says its version is. It's asked once, and again when the
/// file changes: an update replaces it, or what a link to it leads to. One
/// that couldn't be started is asked again next time.
fn version_of(program: &Path, env: &Environment) -> Option<Version> {
    type Seen = HashMap<PathBuf, (SystemTime, Option<Version>)>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let real = program.canonicalize().ok()?;
    let changed = real.metadata().and_then(|file| file.modified()).ok()?;
    let seen = || SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, version)) = seen().get_or_insert_default().get(&real)
        && *at == changed
    {
        return *version;
    }
    let version = match ask_version(program, env) {
        Ok(version) => version,
        Err(error) => {
            tracing::debug!(program = %program.display(), %error, "couldn't ask its version");
            return None;
        }
    };
    seen()
        .get_or_insert_default()
        .insert(real, (changed, version));
    version
}

/// Fails when the program can't be started.
fn ask_version(program: &Path, env: &Environment) -> io::Result<Option<Version>> {
    let mut tries = 0;
    let child = loop {
        let started = Command::new(program)
            .arg("--version")
            .env("PATH", OsStr::new(env.path()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match started {
            // Linux doesn't run a file that's open for writing, as at the end
            // of an update.
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            started => break started?,
        }
    };
    Ok(version_from(child, program))
}

/// What a program that was asked for its version answers.
fn version_from(mut child: Child, program: &Path) -> Option<Version> {
    let deadline = Instant::now() + VERSION_TIMEOUT;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            tracing::warn!(program = %program.display(), "it didn't say its version");
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().ok()?;
    Version::find(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMUM: Version = Version(2, 1, 327);

    #[test]
    fn versions_read_and_compare() {
        let read = |text| Version::find(text);
        assert_eq!(read("2.1.358 (Claude Code)"), Some(Version(2, 1, 358)));
        assert_eq!(read("tool v10.0.3-beta.1"), Some(Version(10, 0, 3)));
        for bad in ["", "Claude Code", "2.1", "a.b.c"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert!(Version(2, 1, 358) > Version(2, 1, 99));
        assert_eq!(Version(2, 1, 358).to_string(), "2.1.358");
    }

    #[test]
    fn only_a_newer_one_that_fits_is_better() {
        let own = |patch| Version(2, 1, patch);
        let bundled = Some(own(347));
        assert!(is_better(own(358), bundled, MINIMUM));
        assert!(!is_better(own(347), bundled, MINIMUM), "the same");
        assert!(!is_better(own(340), bundled, MINIMUM), "older");
        assert!(!is_better(Version(3, 0, 0), bundled, MINIMUM), "too new");
        // Before npm fetched the adapter.
        assert!(is_better(own(340), None, MINIMUM));
        assert!(!is_better(own(300), None, MINIMUM));
        assert!(!is_better(Version(3, 0, 0), None, MINIMUM));
    }

    #[cfg(unix)]
    mod on_disk {
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::Path;

        use super::super::*;
        use crate::builtin::builtin_harnesses;

        const PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";

        fn program(path: &Path, says: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let script = format!("#!/bin/sh\necho x >> \"$0.asked\"\necho '{says}'\n");
            std::fs::write(path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn bundle(packages: &Path, version: &str) {
            let folder = packages.join("@anthropic-ai/claude-agent-sdk");
            std::fs::create_dir_all(&folder).unwrap();
            let json = format!(r#"{{ "version": "0.3.1", "claudeCodeVersion": "{version}" }}"#);
            std::fs::write(folder.join("package.json"), json).unwrap();
        }

        /// A home folder with npx, and the adapter in npm's cache.
        fn home(bundled: &str) -> (tempfile::TempDir, Environment, Harness) {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            program(&bin.join("npx"), "11.0.0");
            let fetched = dir.path().join(".npm/_npx/abc");
            bundle(&fetched.join("node_modules"), bundled);
            let json = format!(r#"{{ "_npx": {{ "packages": ["{PACKAGE}"] }} }}"#);
            std::fs::write(fetched.join("package.json"), json).unwrap();
            let mut env = Environment::default();
            env.set("HOME", dir.path().to_string_lossy());
            env.set("PATH", format!("{}:/usr/bin:/bin", bin.display()));
            (dir, env, builtin_harnesses().swap_remove(0))
        }

        #[test]
        fn a_newer_install_is_given_to_the_adapter() {
            let (dir, env, claude) = home("2.1.347");
            assert_eq!(claude.id, "claude-acp");
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!(
                (cli.to_string().as_str(), &cli.own),
                ("Claude Code 2.1.347", &None)
            );

            let own = dir.path().join("bin/claude");
            program(&own, "2.1.358 (Claude Code)");
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!(cli.version, Some(Version(2, 1, 358)));
            assert_eq!(cli.own.as_deref(), Some(own.as_path()));
            let mut launch = claude.launch(&env, Path::new("/tmp")).unwrap();
            cli.give(&mut launch);
            let own = own.to_string_lossy().into_owned();
            assert!(
                launch
                    .env
                    .contains(&("CLAUDE_CODE_EXECUTABLE".into(), own.clone()))
            );

            // The adapter caught up: its own again, and nothing is set.
            bundle(&dir.path().join(".npm/_npx/abc/node_modules"), "2.1.360");
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!((cli.version, &cli.own), (Some(Version(2, 1, 360)), &None));
            let mut launch = claude.launch(&env, Path::new("/tmp")).unwrap();
            cli.give(&mut launch);
            assert!(
                launch
                    .env
                    .iter()
                    .all(|(key, _)| key != "CLAUDE_CODE_EXECUTABLE")
            );

            // It was asked once, and is asked again after an update.
            let asked = || {
                std::fs::read_to_string(format!("{own}.asked"))
                    .unwrap()
                    .len()
            };
            assert_eq!(asked(), 2);
            let later = SystemTime::now() + Duration::from_secs(60);
            program(Path::new(&own), "2.1.361 (Claude Code)");
            let file = std::fs::File::options().append(true).open(&own).unwrap();
            file.set_modified(later).unwrap();
            // Linux doesn't run a file that's still open for writing.
            drop(file);
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!(cli.version, Some(Version(2, 1, 361)));
        }

        #[test]
        fn one_that_could_not_start_is_asked_again() {
            let (dir, env, _) = home("2.1.347");
            let own = dir.path().join("bin/claude");
            program(&own, "2.1.358 (Claude Code)");
            let allow = |mode| {
                std::fs::set_permissions(&own, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            allow(0o644);
            assert_eq!(version_of(&own, &env), None);
            // The same file, as far as its time of change says.
            allow(0o755);
            assert_eq!(version_of(&own, &env), Some(Version(2, 1, 358)));
        }

        #[test]
        fn what_the_user_chose_stays() {
            let (dir, env, mut claude) = home("2.1.347");
            program(&dir.path().join("bin/claude"), "2.1.358 (Claude Code)");
            let chosen = dir.path().join("mine/claude");
            program(&chosen, "2.1.330 (Claude Code)");
            let path = chosen.to_string_lossy().into_owned();
            claude.env.push(("CLAUDE_CODE_EXECUTABLE".into(), path));
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!(cli.version, Some(Version(2, 1, 330)));
            assert_eq!(cli.own, Some(chosen));
        }

        #[test]
        fn an_adapter_on_path_brings_its_own_too() {
            let (dir, env, claude) = home("2.1.300");
            // As `npm install -g` leaves it: a link into its package.
            let packages = dir.path().join("lib/node_modules");
            let entry = packages.join(PACKAGE).join("dist/index.js");
            program(&entry, "0.118.1");
            bundle(&packages.join(PACKAGE).join("node_modules"), "2.1.350");
            let link = dir.path().join("bin/claude-agent-acp");
            std::os::unix::fs::symlink(&entry, link).unwrap();
            let cli = claude.find_cli(&env).unwrap();
            assert_eq!((cli.version, cli.own), (Some(Version(2, 1, 350)), None));
        }

        #[test]
        fn others_have_none() {
            let (_dir, env, _) = home("2.1.347");
            for harness in builtin_harnesses().iter().skip(1) {
                assert_eq!(harness.find_cli(&env), None, "{}", harness.id);
            }
        }
    }
}
