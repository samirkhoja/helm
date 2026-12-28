//! The ACP agent registry: every agent published at
//! `cdn.agentclientprotocol.com`, with pinned versions.
//!
//! Helm keeps a copy in its data folder and refreshes it in the background
//! with the server's ETag, so it starts instantly and works offline.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use crate::harness::{Harness, HarnessSource, LaunchKind};
use crate::install::{BinaryTarget, current_platform};

pub const REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// The largest registry file Helm accepts.
const MAX_REGISTRY_BYTES: u64 = 8 * 1024 * 1024;

/// One agent in the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub website: Option<String>,
    pub license: Option<String>,
    /// Ways to run it, best first: a verified binary, then npx, then uvx.
    pub launches: Vec<LaunchKind>,
    /// Environment its publisher asks for.
    pub env: Vec<(String, String)>,
    /// It's only published as binaries without a checksum, which Helm
    /// won't download; the user can install it and add it themselves.
    pub unverified: bool,
}

impl RegistryEntry {
    /// How it's distributed, for display (`binary`, `npx`, `uvx`).
    pub fn kinds(&self) -> Vec<&'static str> {
        self.launches
            .iter()
            .map(|launch| match launch {
                LaunchKind::Download { .. } => "binary",
                LaunchKind::Npx { .. } => "npx",
                LaunchKind::Uvx { .. } => "uvx",
                LaunchKind::Program { .. } | LaunchKind::Path { .. } => "program",
            })
            .collect()
    }

    /// Whether any of its launches can work on this machine.
    pub fn runs_here(&self) -> bool {
        self.launches.iter().any(|launch| match launch {
            LaunchKind::Download { targets, .. } => current_platform()
                .is_some_and(|platform| targets.iter().any(|target| target.platform == platform)),
            _ => true,
        })
    }

    pub fn harness(&self) -> Harness {
        Harness {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            launches: self.launches.clone(),
            env: self.env.clone(),
            login_hint: None,
            login_command: None,
            login_note: None,
            api_key_env: None,
            cli: None,
            source: HarnessSource::Registry {
                version: self.version.clone(),
            },
            website: self.website.clone(),
        }
    }
}

#[derive(Deserialize)]
struct RawRegistry {
    agents: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawAgent {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    website: Option<String>,
    repository: Option<String>,
    license: Option<String>,
    #[serde(default)]
    distribution: RawDistribution,
}

#[derive(Deserialize, Default)]
struct RawDistribution {
    binary: Option<BTreeMap<String, RawTarget>>,
    npx: Option<RawPackage>,
    uvx: Option<RawPackage>,
}

#[derive(Deserialize)]
struct RawTarget {
    archive: String,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawPackage {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// Parses a registry document. Agents that don't make sense are skipped.
/// Binaries without an https archive and a SHA-256 are dropped (Helm never
/// runs a download it can't verify); an agent left with no way to run is
/// kept, marked [`RegistryEntry::unverified`].
pub fn parse(json: &str) -> Result<Vec<RegistryEntry>, String> {
    let raw: RawRegistry = serde_json::from_str(json)
        .map_err(|error| format!("the registry is unreadable: {error}"))?;
    let mut entries: Vec<RegistryEntry> = raw
        .agents
        .into_iter()
        .filter_map(|value| match serde_json::from_value::<RawAgent>(value) {
            Ok(agent) => entry(agent),
            Err(error) => {
                tracing::debug!(%error, "skipping a registry agent");
                None
            }
        })
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries.dedup_by(|a, b| a.id == b.id);
    Ok(entries)
}

fn entry(agent: RawAgent) -> Option<RegistryEntry> {
    let valid_id = !agent.id.is_empty()
        && agent
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if !valid_id || agent.name.trim().is_empty() {
        return None;
    }
    let mut launches = Vec::new();
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let offers_binary = agent
        .distribution
        .binary
        .as_ref()
        .is_some_and(|binary| !binary.is_empty());
    if let Some(binary) = agent.distribution.binary {
        let targets: Vec<BinaryTarget> = binary
            .into_iter()
            .filter(|(_, target)| {
                target.archive.starts_with("https://")
                    && target.sha256.len() == 64
                    && target.sha256.chars().all(|c| c.is_ascii_hexdigit())
            })
            .map(|(platform, target)| {
                if current_platform() == Some(platform.as_str()) {
                    env.extend(target.env.clone());
                }
                BinaryTarget {
                    platform,
                    archive: target.archive,
                    cmd: target.cmd,
                    args: target.args,
                    sha256: target.sha256.to_ascii_lowercase(),
                }
            })
            .collect();
        if !targets.is_empty() {
            launches.push(LaunchKind::Download {
                version: agent.version.clone(),
                targets,
            });
        }
    }
    if let Some(npx) = agent.distribution.npx {
        env.extend(npx.env);
        launches.push(LaunchKind::Npx {
            package: at_most(&npx.package),
            args: npx.args,
        });
    }
    if let Some(uvx) = agent.distribution.uvx {
        env.extend(uvx.env);
        launches.push(LaunchKind::Uvx {
            package: uvx.package,
            args: uvx.args,
        });
    }
    if launches.is_empty() && !offers_binary {
        return None;
    }
    let unverified = launches.is_empty();
    Some(RegistryEntry {
        id: agent.id,
        name: agent.name.trim().to_string(),
        version: agent.version,
        description: agent.description.trim().to_string(),
        website: agent.website.or(agent.repository),
        license: agent.license,
        launches,
        env: env.into_iter().collect(),
        unverified,
    })
}

/// `name@1.2.3` becomes `name@<=1.2.3`: npm picks the newest version the
/// user's npm settings allow (`min-release-age`, `before`), never one newer
/// than the registry lists. An exact pin would fail outright for a release
/// younger than the user's minimum age.
fn at_most(package: &str) -> String {
    // A scoped name starts with `@`; the version follows the last `@`.
    let Some(at) = package.rfind('@').filter(|at| *at > 0) else {
        return package.to_string();
    };
    let (name, version) = (&package[..at], &package[at + 1..]);
    let semver = !version.is_empty()
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+')
        && version.starts_with(|c: char| c.is_ascii_digit());
    if semver {
        format!("{name}@<={version}")
    } else {
        package.to_string()
    }
}

#[cfg(test)]
mod version_tests {
    use super::at_most;

    #[test]
    fn exact_npm_pins_become_upper_bounds() {
        assert_eq!(at_most("alpha-acp@1.2.3"), "alpha-acp@<=1.2.3");
        assert_eq!(
            at_most("@agentclientprotocol/claude-agent-acp@0.113.0"),
            "@agentclientprotocol/claude-agent-acp@<=0.113.0"
        );
        assert_eq!(
            at_most("@scope/pkg@2.0.0-beta.1"),
            "@scope/pkg@<=2.0.0-beta.1"
        );
        // Unpinned names, tags and ranges are left alone.
        assert_eq!(at_most("@scope/pkg"), "@scope/pkg");
        assert_eq!(at_most("pkg"), "pkg");
        assert_eq!(at_most("pkg@latest"), "pkg@latest");
        assert_eq!(at_most("pkg@^1.2.0"), "pkg@^1.2.0");
    }
}

/// Helm's copy of the registry, in `<data>/registry/`.
#[derive(Clone, Debug)]
pub struct RegistryCache {
    dir: PathBuf,
}

/// The registry as Helm last saw it.
#[derive(Clone, Debug, Default)]
pub struct CachedRegistry {
    pub entries: Vec<RegistryEntry>,
    /// When Helm last checked it with the server.
    pub checked_at: Option<SystemTime>,
}

pub enum FetchOutcome {
    /// The server's copy hasn't changed.
    Unchanged,
    Updated(Vec<RegistryEntry>),
}

impl RegistryCache {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("registry"),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("registry.json")
    }

    fn etag_file(&self) -> PathBuf {
        self.dir.join("registry.etag")
    }

    /// The saved copy, if there is a readable one.
    pub fn load(&self) -> Option<CachedRegistry> {
        let json = std::fs::read_to_string(self.file()).ok()?;
        let entries = parse(&json).ok()?;
        let checked_at = std::fs::metadata(self.etag_file())
            .or_else(|_| std::fs::metadata(self.file()))
            .and_then(|meta| meta.modified())
            .ok();
        Some(CachedRegistry {
            entries,
            checked_at,
        })
    }

    /// Asks the server for a newer registry (blocking) and saves it.
    pub fn fetch(&self) -> Result<FetchOutcome, String> {
        self.fetch_from(REGISTRY_URL)
    }

    pub(crate) fn fetch_from(&self, url: &str) -> Result<FetchOutcome, String> {
        let etag = std::fs::read_to_string(self.etag_file())
            .ok()
            .filter(|_| self.file().is_file())
            .map(|etag| etag.trim().to_string())
            .filter(|etag| !etag.is_empty());
        let mut request = ureq::get(url);
        if let Some(etag) = &etag {
            request = request.header("If-None-Match", etag);
        }
        let response = request
            .call()
            .map_err(|error| format!("couldn't reach the agent registry: {error}"))?;
        if response.status() == 304 {
            // Record when the copy was confirmed fresh.
            let _ = std::fs::write(self.etag_file(), etag.unwrap_or_default());
            return Ok(FetchOutcome::Unchanged);
        }
        let new_etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_REGISTRY_BYTES)
            .read_to_string(&mut body)
            .map_err(|error| format!("reading the agent registry: {error}"))?;
        let entries = parse(&body)?;
        self.save(&body, new_etag.as_deref())?;
        Ok(FetchOutcome::Updated(entries))
    }

    fn save(&self, json: &str, etag: Option<&str>) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|error| error.to_string())?;
        let partial = self
            .dir
            .join(format!(".registry.json.{}", std::process::id()));
        std::fs::write(&partial, json).map_err(|error| error.to_string())?;
        std::fs::rename(&partial, self.file()).map_err(|error| error.to_string())?;
        std::fs::write(self.etag_file(), etag.unwrap_or_default())
            .map_err(|error| error.to_string())
    }
}
