//! Environment resolution for agent processes.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const PATH_START: &str = "__HELM_PATH_START__";
const PATH_END: &str = "__HELM_PATH_END__";
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(5);

/// The environment agents are launched with.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub vars: Vec<(String, String)>,
    /// Set when the login-shell PATH could not be loaded and the app's own
    /// environment is used instead.
    pub warning: Option<String>,
    /// Where downloaded agents are installed (`<data>/harnesses`).
    pub harness_dir: Option<PathBuf>,
}

impl Environment {
    /// The current process environment, unmodified.
    pub fn inherited() -> Self {
        Self {
            vars: std::env::vars().collect(),
            warning: None,
            harness_dir: None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        match self.vars.iter_mut().find(|(k, _)| k == key) {
            Some((_, existing)) => *existing = value,
            None => self.vars.push((key.to_string(), value)),
        }
    }

    pub fn path(&self) -> &str {
        self.get("PATH").unwrap_or("")
    }

    /// The user's shell (`SHELL`, else zsh).
    pub fn shell(&self) -> &str {
        self.get("SHELL")
            .filter(|shell| !shell.is_empty())
            .unwrap_or("/bin/zsh")
    }
}

/// Resolves PATH from the user's interactive login shell, so a Helm launched
/// from Finder or a desktop launcher finds `npx`, `claude`, `codex`, … just
/// like their terminal does. Falls back to the inherited environment.
pub fn resolve_login_shell_env() -> Environment {
    let mut env = Environment::inherited();
    if cfg!(windows) {
        return env;
    }
    match login_shell_path(env.shell()) {
        Ok(path) => env.set("PATH", path),
        Err(error) => {
            env.warning = Some(format!(
                "Unable to load your login-shell PATH; using the app's PATH instead: {error}"
            ))
        }
    }
    env
}

fn login_shell_path(shell: &str) -> Result<String, String> {
    let script = format!(
        "command printf '%s\\n' '{PATH_START}'; command printf '%s\\n' \"$PATH\"; command printf '%s\\n' '{PATH_END}'"
    );
    let shell_name = Path::new(shell)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(shell)
        .to_string();
    let mut child = Command::new(shell)
        .args(["-ilc", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("start {shell_name}: {error}"))?;

    let deadline = Instant::now() + LOGIN_SHELL_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                return Err(format!("timed out resolving PATH with {shell_name}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(format!("wait for {shell_name}: {error}")),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("read {shell_name}: {error}"))?;
    let path = extract_path(&String::from_utf8_lossy(&output.stdout))?;
    if path.is_empty() {
        return Err(format!("resolved empty PATH from {shell_name}"));
    }
    Ok(path)
}

fn extract_path(output: &str) -> Result<String, String> {
    let start = output.find(PATH_START).ok_or("missing PATH start marker")?;
    let rest = &output[start + PATH_START.len()..];
    let end = rest.find(PATH_END).ok_or("missing PATH end marker")?;
    Ok(rest[..end].trim().to_string())
}

/// Finds an executable on a PATH string (not the process PATH). An absolute
/// path is checked as is.
pub fn find_program(name: &str, path: &str) -> Option<PathBuf> {
    if Path::new(name).is_absolute() {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    let candidates: Vec<String> = if cfg!(windows) {
        ["", ".exe", ".cmd", ".bat"]
            .iter()
            .map(|ext| format!("{name}{ext}"))
            .collect()
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(path).find_map(|dir| {
        candidates
            .iter()
            .map(|candidate| dir.join(candidate))
            .find(|candidate| is_executable(candidate))
    })
}

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && can_run(&metadata))
}

#[cfg(unix)]
fn can_run(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

/// Windows has no execute bit: the extensions `find_program` tries decide
/// what runs.
#[cfg(not(unix))]
fn can_run(_: &std::fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_path_between_markers() {
        let output = format!("motd noise\n{PATH_START}\n/usr/bin:/bin\n{PATH_END}\n");
        assert_eq!(extract_path(&output).unwrap(), "/usr/bin:/bin");
    }

    #[test]
    fn missing_markers_are_errors() {
        assert!(extract_path("nothing here").is_err());
        assert!(extract_path(&format!("{PATH_START}\n/bin")).is_err());
    }

    #[test]
    fn finds_programs_on_a_custom_path() {
        let path = std::env::var("PATH").unwrap_or_default();
        assert!(find_program("sh", &path).is_some());
        assert!(find_program("definitely-not-a-program-helm", &path).is_none());
        // An absolute path is taken as is, wherever PATH points.
        assert!(find_program("/bin/sh", "").is_some());
        assert!(find_program("/definitely/not/here", &path).is_none());
    }

    #[test]
    fn environment_set_replaces_existing() {
        let mut env = Environment::default();
        env.set("PATH", "/a");
        env.set("PATH", "/b");
        assert_eq!(env.path(), "/b");
        assert_eq!(env.vars.len(), 1);
    }
}
