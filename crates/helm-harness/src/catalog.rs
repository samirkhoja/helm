//! Every harness Helm can run: the built-ins, the ACP registry, and the
//! user's own definitions in `harnesses.json`, combined with their choices
//! (which registry agents they added, which they hid, the default).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::builtin::builtin_harnesses;
use crate::harness::{Harness, HarnessSource, LaunchKind};
use crate::registry::RegistryEntry;

/// The user's harness choices, saved as one setting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessPrefs {
    /// Registry agents added to the pickers.
    pub added: Vec<String>,
    /// Harnesses hidden from the pickers.
    pub hidden: Vec<String>,
    /// The harness new threads start with.
    pub default: Option<String>,
    /// API keys saved in the OS credential store, as `harness/VARIABLE`
    /// (the values are never here).
    pub keys: Vec<String>,
}

/// One entry in `harnesses.json`.
///
/// With `command`, it defines a harness (a new one, or a replacement for
/// one with the same id). Without, it adjusts an existing one: `env` is
/// added to its environment (for API keys, say) and `disabled` hides it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessOverride {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    /// A program on PATH, or an absolute path.
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub disabled: bool,
    /// A login command Helm can run for it in its sign-in terminal.
    pub login: Option<Vec<String>>,
    /// The environment variable an API key for it goes in.
    pub api_key_env: Option<String>,
}

/// Where the user's harness definitions live.
pub fn overrides_path(data_dir: &Path) -> PathBuf {
    data_dir.join("harnesses.json")
}

/// A starting `harnesses.json`, written when the user first opens it.
pub const OVERRIDES_TEMPLATE: &str = r#"[
  {
    "id": "my-agent",
    "name": "My agent",
    "description": "Any program that speaks ACP on stdio.",
    "command": "my-agent",
    "args": ["--acp"],
    "env": {},
    "disabled": true
  }
]
"#;

/// Makes sure `harnesses.json` exists and only its owner can read it, since
/// it may hold API keys: creates it from [`OVERRIDES_TEMPLATE`], or tightens
/// the permissions of an existing one.
pub fn prepare_overrides_file(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        return Ok(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    use std::io::Write as _;
    options.open(path)?.write_all(OVERRIDES_TEMPLATE.as_bytes())
}

/// Reads `harnesses.json`. A missing file is no overrides; a broken one is
/// an error to show the user.
pub fn load_overrides(path: &Path) -> Result<Vec<HarnessOverride>, String> {
    match std::fs::read_to_string(path) {
        Ok(json) => parse_overrides(&json),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("couldn't read {}: {error}", path.display())),
    }
}

pub fn parse_overrides(json: &str) -> Result<Vec<HarnessOverride>, String> {
    let overrides: Vec<HarnessOverride> =
        serde_json::from_str(json).map_err(|error| format!("harnesses.json: {error}"))?;
    for entry in &overrides {
        if entry.id.trim().is_empty() {
            return Err("harnesses.json: every entry needs an \"id\".".into());
        }
    }
    Ok(overrides)
}

/// All the harness definitions Helm knows, before the user's choices.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    harnesses: Vec<Harness>,
    registry: Vec<RegistryEntry>,
    disabled: Vec<String>,
}

impl Catalog {
    pub fn new(registry: Vec<RegistryEntry>, overrides: &[HarnessOverride]) -> Self {
        let mut harnesses = builtin_harnesses();
        for harness in &mut harnesses {
            // A registry entry Helm can't run adds nothing to a built-in.
            if let Some(entry) = registry
                .iter()
                .find(|entry| entry.id == harness.id && !entry.unverified)
            {
                merge_registry(harness, entry);
            }
        }
        // Registry agents Helm doesn't build in, for lookup and adding.
        for entry in &registry {
            if !harnesses.iter().any(|harness| harness.id == entry.id) {
                harnesses.push(entry.harness());
            }
        }
        let mut disabled = Vec::new();
        for entry in overrides {
            if entry.disabled {
                disabled.push(entry.id.clone());
            }
            match harnesses.iter_mut().find(|harness| harness.id == entry.id) {
                Some(harness) => apply_override(harness, entry),
                None => {
                    if let Some(harness) = custom(entry) {
                        harnesses.push(harness);
                    }
                }
            }
        }
        Self {
            harnesses,
            registry,
            disabled,
        }
    }

    /// Every harness, listed or not (threads keep working with agents the
    /// user later removes from the pickers).
    pub fn all(&self) -> &[Harness] {
        &self.harnesses
    }

    pub fn get(&self, id: &str) -> Option<&Harness> {
        self.harnesses.iter().find(|harness| harness.id == id)
    }

    pub fn registry(&self) -> &[RegistryEntry] {
        &self.registry
    }

    /// Whether `id` is one of Helm's own harnesses or a custom one (always
    /// listed unless hidden), rather than a registry agent to add.
    pub fn is_standard(&self, id: &str) -> bool {
        builtin_harnesses().iter().any(|harness| harness.id == id)
            || self
                .get(id)
                .is_some_and(|harness| harness.source == HarnessSource::Custom)
    }

    /// The harnesses the pickers offer, in order: built-ins, then custom
    /// ones, then registry agents the user added.
    pub fn listed(&self, prefs: &HarnessPrefs) -> Vec<Harness> {
        let shown = |harness: &&Harness| {
            !prefs.hidden.contains(&harness.id) && !self.disabled.contains(&harness.id)
        };
        let mut listed: Vec<Harness> = self
            .harnesses
            .iter()
            .filter(|harness| self.is_standard(&harness.id))
            .filter(shown)
            .cloned()
            .collect();
        for id in &prefs.added {
            if let Some(harness) = self.get(id).filter(shown)
                && !listed.iter().any(|listed| listed.id == harness.id)
            {
                listed.push(harness.clone());
            }
        }
        listed
    }
}

/// Uses the registry's pinned packages and verified binaries for a
/// built-in, keeping the user's own installs (programs on PATH) first and
/// Helm's name, description and sign-in hint.
fn merge_registry(harness: &mut Harness, entry: &RegistryEntry) {
    let mut launches: Vec<LaunchKind> = harness
        .launches
        .iter()
        .filter(|launch| matches!(launch, LaunchKind::Program { .. } | LaunchKind::Path { .. }))
        .cloned()
        .collect();
    launches.extend(entry.launches.iter().cloned());
    harness.launches = launches;
    harness.env = entry.env.clone();
    harness.source = HarnessSource::Registry {
        version: entry.version.clone(),
    };
    harness.website = entry.website.clone();
}

fn command_launch(command: &str, args: &[String]) -> LaunchKind {
    let path = Path::new(command);
    if path.is_absolute() {
        LaunchKind::Path {
            program: path.to_path_buf(),
            args: args.to_vec(),
        }
    } else {
        LaunchKind::Program {
            program: command.to_string(),
            args: args.to_vec(),
        }
    }
}

fn apply_override(harness: &mut Harness, entry: &HarnessOverride) {
    if let Some(command) = &entry.command {
        harness.launches = vec![command_launch(command, &entry.args)];
        harness.source = HarnessSource::Custom;
        harness.env.clear();
        harness.cli = None;
    }
    if let Some(name) = &entry.name {
        harness.name = name.clone();
    }
    if let Some(description) = &entry.description {
        harness.description = description.clone();
    }
    if let Some(login) = entry.login.clone().filter(|login| !login.is_empty()) {
        harness.login_command = Some(login);
    }
    if let Some(name) = &entry.api_key_env {
        harness.api_key_env = Some(name.clone());
    }
    for (key, value) in &entry.env {
        harness.env.retain(|(existing, _)| existing != key);
        harness.env.push((key.clone(), value.clone()));
    }
}

fn custom(entry: &HarnessOverride) -> Option<Harness> {
    let command = entry.command.as_ref()?;
    Some(Harness {
        id: entry.id.clone(),
        name: entry.name.clone().unwrap_or_else(|| entry.id.clone()),
        description: entry.description.clone().unwrap_or_default(),
        launches: vec![command_launch(command, &entry.args)],
        env: entry
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        login_hint: None,
        login_command: entry.login.clone().filter(|login| !login.is_empty()),
        login_note: None,
        api_key_env: entry.api_key_env.clone(),
        cli: None,
        source: HarnessSource::Custom,
        website: None,
    })
}
