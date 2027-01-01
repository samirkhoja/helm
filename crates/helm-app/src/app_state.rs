//! Process-wide state: the agent environment, the harness catalog and the
//! user's harness choices, and the store.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use async_channel::Receiver;
use futures::FutureExt as _;
use futures::future::Shared;
use gpui_kit::{App, AsyncApp, Global, Task};
use helm_acp::{
    AgentHandle, AgentLaunch, AgentOutput, Learned, SessionReady, SessionSetup, SignOut,
    offered_commands,
};
use helm_core::{ConfigOption, ModelSettings, SlashCommand};
use helm_harness::{
    Availability, Catalog, Cli, Environment, FetchOutcome, Harness, HarnessPrefs, RegistryCache,
    RegistryEntry, load_overrides, overrides_path, resolve_login_shell_env,
};
use helm_store::Store;

use crate::slash_commands::KnownCommands;

/// The setting that turns Xcode's tools for agents off ("off").
const XCODE_TOOLS_KEY: &str = "tools.xcode";
const ARCH_TOOLS_KEY: &str = "tools.architecture";
/// The setting that turns notifications and the Dock badge off ("off").
const NOTIFICATIONS_KEY: &str = "notifications";
/// The setting that holds [`HarnessPrefs`].
const PREFS_KEY: &str = "harnesses";
/// The setting that holds each agent's last offered settings.
const AGENT_SETTINGS_KEY: &str = "agent-settings";
const LEVELS_KEY: &str = "agent-levels";
/// The setting that holds what each agent offers with each of its models.
const MODEL_SETTINGS_KEY: &str = "agent-model-settings";
/// The setting that lists the agents that can sign out.
const SIGN_OUT_KEY: &str = "agent-sign-out";
/// The setting that says which agents take pictures.
const IMAGES_KEY: &str = "agent-images";
/// The setting that holds [`KnownCommands`].
const COMMANDS_KEY: &str = "agent-commands";
/// The setting that holds the version of each agent Helm last saw.
const VERSIONS_KEY: &str = "agent-versions";
/// The setting that holds the size of each agent's context window.
const WINDOWS_KEY: &str = "agent-context-windows";
/// How long Helm waits for an agent it starts only to learn its settings,
/// or to sign out.
const LEARN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an agent started only to learn its settings has to list its slash
/// commands after that. Codex takes over two seconds to find its skills.
const COMMANDS_TIMEOUT: Duration = Duration::from_secs(6);
/// How stale the registry copy may get before Helm checks it at startup.
const REGISTRY_MAX_AGE: Duration = Duration::from_secs(60 * 60);

pub struct AppState {
    /// The login-shell environment, resolved in the background at startup.
    env: Option<Environment>,
    catalog: Catalog,
    prefs: HarnessPrefs,
    /// What the pickers show: `catalog.listed(prefs)`.
    listed: Rc<[Harness]>,
    /// Each harness's state on this machine (every harness Helm knows), once
    /// the environment is known.
    status: HashMap<String, HarnessStatus>,
    /// The agent each adapter runs, as last looked up (see [`find_cli`]).
    clis: HashMap<String, Cli>,
    /// How many tokens each agent's context holds, as its last session said.
    windows: HashMap<String, u64>,
    /// Where threads are saved; `None` if the database could not be opened.
    store: Option<Store>,
    registry: Vec<RegistryEntry>,
    pub registry_checked: Option<SystemTime>,
    pub registry_refreshing: bool,
    pub registry_error: Option<String>,
    /// A problem reading `harnesses.json`.
    pub overrides_error: Option<String>,
    /// Harnesses being downloaded now. Everyone who wants one waits on the
    /// same download.
    installs: HashMap<String, Install>,
    /// The last install problem per harness.
    pub install_errors: HashMap<String, String>,
    /// The settings (models, modes, …) each agent offered when a session of
    /// it last started, so a new thread can show them before its agent runs.
    /// Saved between runs.
    agent_settings: HashMap<String, Vec<ConfigOption>>,
    /// The same with the reasoning level the human last chose, for new threads
    /// of theirs. Made from `agent_settings` and `levels`.
    starting_settings: HashMap<String, Vec<ConfigOption>>,
    /// The reasoning level the human last chose, by agent and model. Saved
    /// between runs.
    levels: HashMap<String, HashMap<String, String>>,
    /// What each agent offered with each of its models, by model, without
    /// the model setting: reasoning levels can differ between models. Saved
    /// between runs.
    model_settings: HashMap<String, ModelSettings>,
    /// The version of each agent Helm last saw, as it reports it. What Helm
    /// learned about an agent's models is forgotten when it changes: a new
    /// version can rename its modes. Saved between runs.
    versions: HashMap<String, String>,
    /// Agents being started once, only to learn their settings.
    learning: HashSet<String>,
    /// Agents whose settings Helm refreshed, or tried to, in this run: it
    /// does that once per run, so new models and changed defaults show up.
    refreshed: HashSet<String>,
    /// Agents that said they can sign the user out. Saved between runs.
    can_sign_out: HashSet<String>,
    /// Whether each agent takes pictures in a prompt, as its last session
    /// said. Saved between runs.
    images: HashMap<String, bool>,
    /// The slash commands each agent offered, for threads whose agent isn't
    /// running yet. Saved between runs.
    commands: KnownCommands,
    /// Whether agents in Xcode projects get Xcode's tools.
    xcode_tools: bool,
    /// Whether agents keep the architecture map of repositories that have one.
    arch_tools: bool,
    /// Whether Helm tells the human, while it's in the background, when a
    /// thread finishes or needs approval (see notify.rs).
    notifications: bool,
}

impl Global for AppState {}

/// A harness on this machine, worked out when the environment or the
/// harnesses change, so views never look at the disk while drawing.
#[derive(Clone, Debug)]
pub struct HarnessStatus {
    pub availability: Availability,
    /// What it runs (`claude-agent-acp`, `npx @google/gemini-cli`), when ready.
    pub runs: Option<String>,
    /// Versions Helm downloaded earlier, other than the current one.
    pub older_versions: Vec<String>,
    /// Its login command's program is installed.
    pub login_ready: bool,
}

/// A download in progress; it resolves to the install's outcome.
pub type Install = Shared<Task<Result<(), String>>>;

impl AppState {
    /// Before anything is known or read.
    fn new(store: Option<Store>) -> Self {
        Self {
            env: None,
            catalog: Catalog::default(),
            prefs: HarnessPrefs::default(),
            listed: Rc::from([]),
            status: HashMap::new(),
            clis: HashMap::new(),
            windows: HashMap::new(),
            store,
            registry: Vec::new(),
            registry_checked: None,
            registry_refreshing: false,
            registry_error: None,
            overrides_error: None,
            installs: HashMap::new(),
            install_errors: HashMap::new(),
            agent_settings: HashMap::new(),
            starting_settings: HashMap::new(),
            levels: HashMap::new(),
            model_settings: HashMap::new(),
            versions: HashMap::new(),
            learning: HashSet::new(),
            refreshed: HashSet::new(),
            can_sign_out: HashSet::new(),
            images: HashMap::new(),
            commands: KnownCommands::default(),
            xcode_tools: true,
            arch_tools: true,
            notifications: true,
        }
    }

    pub fn xcode_tools(&self) -> bool {
        self.xcode_tools
    }

    pub fn arch_tools(&self) -> bool {
        self.arch_tools
    }

    /// Takes effect for agents started from now on.
    pub fn set_arch_tools(&mut self, on: bool) {
        self.arch_tools = on;
        if let Some(store) = &self.store {
            store.set_setting(ARCH_TOOLS_KEY, if on { "on" } else { "off" });
        }
    }

    /// Turns Xcode's tools for agents on or off, for agents started from now on.
    pub fn set_xcode_tools(&mut self, on: bool) {
        self.xcode_tools = on;
        if let Some(store) = &self.store {
            store.set_setting(XCODE_TOOLS_KEY, if on { "on" } else { "off" });
        }
    }

    /// A setting as it was saved.
    pub fn setting(&self, key: &str) -> Option<String> {
        self.store.as_ref()?.setting(key).ok().flatten()
    }

    pub fn save_setting(&self, key: &str, value: &str) {
        if let Some(store) = &self.store {
            store.set_setting(key, value);
        }
    }

    pub fn notifications(&self) -> bool {
        self.notifications
    }

    /// Turns notifications and the Dock badge on or off.
    pub fn set_notifications(&mut self, on: bool) {
        self.notifications = on;
        if let Some(store) = &self.store {
            store.set_setting(NOTIFICATIONS_KEY, if on { "on" } else { "off" });
        }
    }

    /// What `harness` offered as settings when a session of it last started
    /// (empty when Helm hasn't seen it yet).
    pub fn agent_settings(&self, harness: &str) -> &[ConfigOption] {
        self.agent_settings
            .get(harness)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// What a new thread of the human's starts with on `harness`: what the
    /// agent last offered, on the reasoning level they last chose for that
    /// model.
    pub fn starting_settings(&self, harness: &str) -> &[ConfigOption] {
        self.starting_settings
            .get(harness)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The reasoning level the human last chose for a model of `harness`.
    pub fn level_for(&self, harness: &str, model: &str) -> Option<&str> {
        self.levels.get(harness)?.get(model).map(String::as_str)
    }

    /// The human chose a reasoning level: new threads on that model start
    /// with it. Agents have defaults of their own, but those change with
    /// their versions and models.
    pub fn remember_level(&mut self, harness: &str, model: &str, level: &str) {
        self.levels
            .entry(harness.to_string())
            .or_default()
            .insert(model.to_string(), level.to_string());
        self.refresh_starting(harness);
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.levels)) {
            store.set_setting(LEVELS_KEY, &json);
        }
    }

    fn refresh_starting(&mut self, harness: &str) {
        let mut options = self.agent_settings(harness).to_vec();
        let model = helm_core::model_setting(&options)
            .and_then(ConfigOption::current_value)
            .unwrap_or_default();
        let level = helm_core::reasoning_setting(&options)
            .map(|setting| setting.id.clone())
            .zip(self.level_for(harness, model).map(str::to_string));
        // Kept only if it's still offered.
        helm_core::keep_choices(&mut options, level.as_slice());
        self.starting_settings.insert(harness.to_string(), options);
    }

    /// `harness`'s model setting as it last offered it, if it has one.
    pub fn model_setting(&self, harness: &str) -> Option<&ConfigOption> {
        helm_core::model_setting(self.agent_settings(harness))
    }

    /// `harness`'s reasoning-level setting as it last offered it, if it has
    /// one.
    pub fn reasoning_setting(&self, harness: &str) -> Option<&ConfigOption> {
        helm_core::reasoning_setting(self.agent_settings(harness))
    }

    /// What `harness` offers with `model` chosen (its default model when
    /// `None`), as Helm learned it; what a new session offers when Helm
    /// hasn't seen that model.
    pub fn settings_for_model(
        &self,
        harness: &str,
        model: Option<&str>,
    ) -> Cow<'_, [ConfigOption]> {
        model
            .and_then(|model| self.learned_settings(harness, model))
            .map_or(Cow::Borrowed(self.agent_settings(harness)), Cow::Owned)
    }

    /// What `harness` offers with `model` chosen, if Helm has learned it.
    pub fn learned_settings(&self, harness: &str, model: &str) -> Option<Vec<ConfigOption>> {
        let learned = self.model_settings.get(harness)?;
        helm_core::settings_for_model(self.agent_settings(harness), learned, model)
    }

    /// `harness`'s reasoning-level setting with `model` chosen (see
    /// [`Self::settings_for_model`]).
    pub fn reasoning_for_model(&self, harness: &str, model: Option<&str>) -> Option<ConfigOption> {
        helm_core::reasoning_setting(&self.settings_for_model(harness, model)).cloned()
    }

    /// The agent `harness`'s adapter runs, and its version, once it's known.
    pub fn cli(&self, harness: &str) -> Option<&Cli> {
        self.clis.get(harness)
    }

    /// How many tokens `harness`'s context holds, once a session has said.
    pub fn context_window(&self, harness: &str) -> Option<u64> {
        self.windows.get(harness).copied()
    }

    pub fn note_context_window(&mut self, harness: &str, tokens: u64) {
        if tokens == 0 {
            return;
        }
        self.windows.insert(harness.to_string(), tokens);
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.windows)) {
            store.set_setting(WINDOWS_KEY, &json);
        }
    }

    /// Whether Helm is starting `harness` to learn its settings.
    pub fn is_learning(&self, harness: &str) -> bool {
        self.learning.contains(harness)
    }

    /// Whether Helm should start `harness` to learn its settings: it
    /// hasn't seen them (it tries again until it has), or it hasn't
    /// refreshed them in this run.
    fn needs_learning(&self, harness: &str) -> bool {
        self.agent_settings(harness).is_empty() || !self.refreshed.contains(harness)
    }

    /// Keeps what `harness` offered with each of its models, forgetting
    /// models it no longer offers.
    fn remember_models(&mut self, harness: &str, learned: ModelSettings) {
        let offered: Vec<String> = helm_core::model_setting(self.agent_settings(harness))
            .map(|setting| {
                setting
                    .choices()
                    .iter()
                    .map(|choice| choice.value.clone())
                    .collect()
            })
            .unwrap_or_default();
        let known = self.model_settings.entry(harness.to_string()).or_default();
        let before = known.clone();
        known.retain(|model, _| offered.contains(model));
        known.extend(learned);
        if *known != before {
            self.save_model_settings();
        }
    }

    /// Keeps `options`, which `harness` offered with one of its models
    /// chosen, as that model's.
    pub fn remember_model_settings(&mut self, harness: &str, options: &[ConfigOption]) {
        let known = self.model_settings.entry(harness.to_string()).or_default();
        if helm_core::learn_model_settings(known, options) {
            self.save_model_settings();
        }
    }

    /// Notes the version of `harness` a session of it reported, and of the
    /// agent behind it when it's an adapter. When they differ from what Helm
    /// saw before (one was updated while Helm ran, say), what Helm learned
    /// about its models is forgotten, and true says to learn it again.
    pub fn note_version(&mut self, harness: &str, version: Option<&str>) -> bool {
        let Some(version) = full_version(version, self.cli(harness)) else {
            return false;
        };
        let version = version.as_str();
        let before = self
            .versions
            .insert(harness.to_string(), version.to_string());
        if before.as_deref() == Some(version) {
            return false;
        }
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.versions)) {
            store.set_setting(VERSIONS_KEY, &json);
        }
        let Some(before) = before else {
            return false;
        };
        tracing::info!(
            harness,
            before,
            version,
            "agent updated; learning its models again"
        );
        if self.model_settings.remove(harness).is_some() {
            self.save_model_settings();
        }
        self.refreshed.remove(harness);
        true
    }

    fn save_model_settings(&self) {
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.model_settings))
        {
            store.set_setting(MODEL_SETTINGS_KEY, &json);
        }
    }

    /// Keeps what a new session of `harness` offered, for the next new thread.
    pub fn remember_settings(&mut self, harness: &str, options: &[ConfigOption]) {
        if options.is_empty() || self.agent_settings(harness) == options {
            return;
        }
        self.agent_settings
            .insert(harness.to_string(), options.to_vec());
        self.refresh_starting(harness);
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.agent_settings))
        {
            store.set_setting(AGENT_SETTINGS_KEY, &json);
        }
    }

    /// Whether `harness` can sign the user out, as its last session said.
    pub fn can_sign_out(&self, harness: &str) -> bool {
        self.can_sign_out.contains(harness)
    }

    /// Keeps what an agent's session said about signing out.
    pub fn note_sign_out(&mut self, harness: &str, can: bool) {
        let changed = if can {
            self.can_sign_out.insert(harness.to_string())
        } else {
            self.can_sign_out.remove(harness)
        };
        if changed
            && let (Some(store), Ok(json)) =
                (&self.store, serde_json::to_string(&self.can_sign_out))
        {
            store.set_setting(SIGN_OUT_KEY, &json);
        }
    }

    /// Whether `harness` takes pictures in a prompt. `None` until Helm has
    /// started it once.
    pub fn takes_images(&self, harness: &str) -> Option<bool> {
        self.images.get(harness).copied()
    }

    /// Keeps whether `harness` takes pictures, as a session of it said.
    pub fn note_images(&mut self, harness: &str, takes: bool) {
        if self.images.insert(harness.to_string(), takes) != Some(takes)
            && let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.images))
        {
            store.set_setting(IMAGES_KEY, &json);
        }
    }

    /// The slash commands `harness` last offered in `folder`, if it ran there.
    pub fn commands_in(&self, harness: &str, folder: &Path) -> Option<&[SlashCommand]> {
        self.commands.in_folder(harness, folder)
    }

    /// The slash commands `harness` likely offers in a folder it hasn't run in.
    pub fn commands_anywhere(&self, harness: &str) -> Cow<'_, [SlashCommand]> {
        self.commands.anywhere(harness)
    }

    /// Keeps the slash commands `harness` offers in `folder`, as a session
    /// there said.
    pub fn note_commands(&mut self, harness: &str, folder: &Path, commands: &[SlashCommand]) {
        if self.commands.remember(harness, folder, commands)
            && let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.commands))
        {
            store.set_setting(COMMANDS_KEY, &json);
        }
    }

    pub fn is_installing(&self, id: &str) -> bool {
        self.installs.contains_key(id)
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn env(&self) -> Option<&Environment> {
        self.env.as_ref()
    }

    /// The login-shell environment, or Helm's own until that is known.
    pub fn env_or_inherited(&self) -> Environment {
        self.env.clone().unwrap_or_else(Environment::inherited)
    }

    /// The harnesses the pickers offer.
    pub fn harnesses(&self) -> &[Harness] {
        &self.listed
    }

    /// The same, to keep without borrowing the app state.
    pub fn listed(&self) -> Rc<[Harness]> {
        self.listed.clone()
    }

    pub fn status(&self, id: &str) -> Option<&HarnessStatus> {
        self.status.get(id)
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn prefs(&self) -> &HarnessPrefs {
        &self.prefs
    }

    /// The harness with this id (listed or not), or a stand-in that reports
    /// it is unavailable.
    pub fn harness_or_unknown(&self, id: &str) -> Harness {
        self.catalog
            .get(id)
            .cloned()
            .unwrap_or_else(|| Harness::unknown(id))
    }

    /// A harness's name, or its id when Helm no longer knows it.
    pub fn harness_name(&self, id: &str) -> String {
        self.catalog
            .get(id)
            .map_or_else(|| id.to_string(), |harness| harness.name.clone())
    }

    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    pub fn availability(&self, id: &str) -> Option<&Availability> {
        self.status.get(id).map(|status| &status.availability)
    }

    /// The harness new threads start with: the user's default, else
    /// `HELM_HARNESS`, else the first one ready to run.
    pub fn default_harness(&self) -> Harness {
        self.default_ref()
            .cloned()
            .unwrap_or_else(|| Harness::unknown("none"))
    }

    fn default_ref(&self) -> Option<&Harness> {
        let listed = |id: &str| self.listed.iter().find(|harness| harness.id == id);
        if let Some(harness) = self.prefs.default.as_deref().and_then(listed) {
            return Some(harness);
        }
        if let Ok(id) = std::env::var("HELM_HARNESS")
            && let Some(harness) = listed(&id).or_else(|| self.catalog.get(&id))
        {
            return Some(harness);
        }
        self.listed
            .iter()
            .find(|harness| {
                self.availability(&harness.id)
                    .is_some_and(Availability::is_ready)
            })
            .or_else(|| self.listed.first())
    }

    /// `harness`'s login command, if its program is installed.
    pub fn login_command(&self, harness: &Harness) -> Option<Vec<String>> {
        harness.login_command.clone().filter(|_| {
            self.status(&harness.id)
                .is_some_and(|status| status.login_ready)
        })
    }

    pub fn is_default(&self, id: &str) -> bool {
        self.default_ref().is_some_and(|harness| harness.id == id)
    }

    fn set_env(&mut self, mut env: Environment) {
        env.harness_dir = harness_dir();
        self.env = Some(env);
        self.recompute_availability();
    }

    fn recompute_availability(&mut self) {
        let Some(env) = &self.env else {
            return;
        };
        self.status = self
            .catalog
            .all()
            .iter()
            .map(|harness| {
                let (availability, runs) = match harness.launch(env, Path::new(".")) {
                    Ok(launch) => (
                        Availability::Ready,
                        Some(launch_label(&launch.program, &launch.args)),
                    ),
                    Err(availability) => (availability, None),
                };
                let status = HarnessStatus {
                    availability,
                    runs,
                    older_versions: harness.installed_versions(env),
                    login_ready: harness.login_program(env).is_ok(),
                };
                (harness.id.clone(), status)
            })
            .collect();
    }

    /// Rebuilds the catalog from the registry copy and `harnesses.json`.
    fn rebuild(&mut self) {
        let overrides = match data_dir().map(|dir| load_overrides(&overrides_path(&dir))) {
            Some(Ok(overrides)) => {
                self.overrides_error = None;
                overrides
            }
            Some(Err(error)) => {
                self.overrides_error = Some(error);
                Vec::new()
            }
            None => Vec::new(),
        };
        self.catalog = Catalog::new(self.registry.clone(), &overrides);
        self.listed = self.catalog.listed(&self.prefs).into();
        self.recompute_availability();
    }

    fn save_prefs(&mut self) {
        self.listed = self.catalog.listed(&self.prefs).into();
        if let (Some(store), Ok(json)) = (&self.store, serde_json::to_string(&self.prefs)) {
            store.set_setting(PREFS_KEY, &json);
        }
    }

    pub fn set_default(&mut self, id: &str) {
        self.prefs.default = Some(id.to_string());
        self.prefs.hidden.retain(|hidden| hidden != id);
        self.save_prefs();
    }

    /// Adds a registry agent to the pickers.
    pub fn add(&mut self, id: &str) {
        self.prefs.hidden.retain(|hidden| hidden != id);
        if !self.catalog.is_standard(id) && !self.prefs.added.iter().any(|added| added == id) {
            self.prefs.added.push(id.to_string());
        }
        self.save_prefs();
    }

    /// Environment variables with a key saved for `harness`.
    pub fn api_key_variables(&self, harness: &str) -> Vec<String> {
        let prefix = crate::secrets::account(harness, "");
        self.prefs
            .keys
            .iter()
            .filter_map(|key| key.strip_prefix(&prefix).map(str::to_string))
            .collect()
    }

    /// Records whether a key is saved (its value is in the credential store).
    fn note_api_key(&mut self, harness: &str, variable: &str, saved: bool) {
        let key = crate::secrets::account(harness, variable);
        let known = self.prefs.keys.contains(&key);
        if saved && !known {
            self.prefs.keys.push(key);
        } else if !saved && known {
            self.prefs.keys.retain(|existing| existing != &key);
        } else {
            return;
        }
        self.save_prefs();
    }

    /// Takes a harness out of the pickers. Threads that use it keep working.
    pub fn remove(&mut self, id: &str) {
        self.prefs.added.retain(|added| added != id);
        if self.catalog.is_standard(id) && !self.prefs.hidden.iter().any(|hidden| hidden == id) {
            self.prefs.hidden.push(id.to_string());
        }
        if self.prefs.default.as_deref() == Some(id) {
            self.prefs.default = None;
        }
        self.save_prefs();
    }
}

/// The state without the environment, for tests: no agent can start.
#[cfg(test)]
pub fn init_for_tests(cx: &mut App) {
    cx.set_global(AppState::new(None));
}

/// The same, with somewhere to save things.
#[cfg(test)]
pub fn init_with_store_for_tests(store: Store, cx: &mut App) {
    cx.set_global(AppState::new(Some(store)));
}

pub fn init(cx: &mut App) {
    let store = open_store();
    if let Some(store) = store.clone() {
        // The writer batches for a moment; don't lose the last changes on quit.
        cx.on_app_quit(move |_| {
            store.flush();
            async {}
        })
        .detach();
    }
    let prefs = store
        .as_ref()
        .and_then(|store| store.setting(PREFS_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    // The registry copy from the last run, so registry agents resolve at once.
    let cached = data_dir()
        .map(|dir| RegistryCache::new(&dir))
        .and_then(|cache| cache.load())
        .unwrap_or_default();
    let mut state = AppState {
        prefs,
        registry: cached.entries,
        registry_checked: cached.checked_at,
        ..AppState::new(store)
    };
    if let Some(store) = &state.store {
        state.xcode_tools = store
            .setting(XCODE_TOOLS_KEY)
            .ok()
            .flatten()
            .is_none_or(|value| value != "off");
        state.arch_tools = store
            .setting(ARCH_TOOLS_KEY)
            .ok()
            .flatten()
            .is_none_or(|value| value != "off");
        state.notifications = store
            .setting(NOTIFICATIONS_KEY)
            .ok()
            .flatten()
            .is_none_or(|value| value != "off");
        state.agent_settings = store
            .setting(AGENT_SETTINGS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.model_settings = store
            .setting(MODEL_SETTINGS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.levels = store
            .setting(LEVELS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.can_sign_out = store
            .setting(SIGN_OUT_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.images = store
            .setting(IMAGES_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.commands = store
            .setting(COMMANDS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.versions = store
            .setting(VERSIONS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        state.windows = store
            .setting(WINDOWS_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
    }
    let known: Vec<String> = state.agent_settings.keys().cloned().collect();
    for harness in known {
        state.refresh_starting(&harness);
    }
    state.rebuild();
    let stale = state
        .registry_checked
        .and_then(|checked| checked.elapsed().ok())
        .is_none_or(|age| age > REGISTRY_MAX_AGE);
    cx.set_global(state);

    // Whether Xcode can give agents its tools, for the settings page.
    cx.spawn(async move |cx| {
        cx.background_executor()
            .spawn(async { helm_sim::xcode::tools_available() })
            .await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();

    cx.spawn(async move |cx| {
        let env = cx
            .background_executor()
            .spawn(async { resolve_login_shell_env() })
            .await;
        if let Some(warning) = &env.warning {
            tracing::warn!("{warning}");
        }
        cx.update(|cx| {
            cx.global_mut::<AppState>().set_env(env);
            look_up_clis(cx);
            cx.refresh_windows();
        });
    })
    .detach();

    if stale && std::env::var_os("HELM_OFFLINE").is_none() {
        refresh_registry(cx);
    }
}

/// Checks the ACP registry for changes in the background.
pub fn refresh_registry(cx: &mut App) {
    let Some(dir) = data_dir() else {
        return;
    };
    let state = cx.global_mut::<AppState>();
    if state.registry_refreshing {
        return;
    }
    state.registry_refreshing = true;
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { RegistryCache::new(&dir).fetch() })
            .await;
        cx.update(|cx| {
            let state = cx.global_mut::<AppState>();
            state.registry_refreshing = false;
            match result {
                Ok(outcome) => {
                    state.registry_error = None;
                    state.registry_checked = Some(SystemTime::now());
                    if let FetchOutcome::Updated(entries) = outcome {
                        state.registry = entries;
                        state.rebuild();
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "registry refresh failed");
                    state.registry_error = Some(error);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Re-reads `harnesses.json`.
pub fn reload_overrides(cx: &mut App) {
    cx.global_mut::<AppState>().rebuild();
    cx.refresh_windows();
}

/// Downloads a harness's pinned binary in the background (the Install
/// button in settings).
pub fn install(id: &str, cx: &mut App) {
    install_task(id, None, cx);
}

/// Starts downloading a harness's pinned binary, or joins the download
/// already under way, so settings and threads never fetch one twice. Uses
/// `env` when Helm's own environment isn't known yet. When it finishes, the
/// harness's availability is checked again everywhere.
pub fn install_task(id: &str, env: Option<Environment>, cx: &mut App) -> Option<Install> {
    let state = cx.global_mut::<AppState>();
    if let Some(install) = state.installs.get(id) {
        return Some(install.clone());
    }
    let env = state.env.clone().or(env)?;
    let harness = state.harness_or_unknown(id);
    state.install_errors.remove(id);
    let key = id.to_string();
    let install = cx
        .spawn(async move |cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(feature = "dev-tools")]
                    if crate::dev::pretend_install(&harness.id) {
                        return Ok(());
                    }
                    harness.install(&env).map(|_| ())
                })
                .await;
            cx.update(|cx| {
                let state = cx.global_mut::<AppState>();
                state.installs.remove(&key);
                if let Err(error) = &result {
                    state.install_errors.insert(key.clone(), error.clone());
                }
                state.recompute_availability();
                cx.refresh_windows();
            });
            result
        })
        .shared();
    cx.global_mut::<AppState>()
        .installs
        .insert(id.to_string(), install.clone());
    // The download finishes even if whoever asked for it stops waiting.
    cx.spawn({
        let install = install.clone();
        async move |_: &mut AsyncApp| {
            let _ = install.await;
        }
    })
    .detach();
    cx.refresh_windows();
    Some(install)
}

/// Helm's data folder (`HELM_DATA_DIR`, or the platform's config folder).
#[cfg(not(test))]
pub fn data_dir() -> Option<PathBuf> {
    Some(helm_store::default_path()?.parent()?.to_path_buf())
}

/// A test keeps out of the real one.
#[cfg(test)]
pub fn data_dir() -> Option<PathBuf> {
    Some(folder_for_tests().join("data"))
}

/// A folder of the running test's own, which goes away with it.
#[cfg(test)]
pub fn folder_for_tests() -> PathBuf {
    thread_local! {
        static FOLDER: tempfile::TempDir = tempfile::tempdir().unwrap();
    }
    FOLDER.with(|folder| folder.path().canonicalize().unwrap())
}

/// Where Helm installs agents it downloads: `<data>/harnesses`.
fn harness_dir() -> Option<PathBuf> {
    Some(data_dir()?.join("harnesses"))
}

fn open_store() -> Option<Store> {
    let path = helm_store::default_path()?;
    match Store::open(&path) {
        Ok(store) => {
            tracing::info!(path = %path.display(), "opened the Helm database");
            Some(store)
        }
        Err(error) => {
            tracing::error!(path = %path.display(), "{error:#}; threads will not be saved");
            None
        }
    }
}

/// Waits until the login-shell environment is known, resolving it if needed.
pub async fn environment(cx: &mut AsyncApp) -> Environment {
    if let Some(env) = cx.update(|cx| AppState::global(cx).env().cloned()) {
        return env;
    }
    let mut env = cx
        .background_executor()
        .spawn(async { resolve_login_shell_env() })
        .await;
    env.harness_dir = harness_dir();
    env
}

/// How to start `harness` in `root`: its program, or why it can't start yet.
pub fn agent_launch(
    harness: &Harness,
    env: &Environment,
    root: &Path,
) -> Result<AgentLaunch, Availability> {
    #[cfg(feature = "dev-tools")]
    if let Some(pretend) = crate::dev::pretend_installable(&harness.id) {
        return Err(pretend);
    }
    harness.launch(env, root)
}

/// Looks up which copy of the agent `harness`'s adapter should run, in the
/// background, for its next launch (see [`Harness::find_cli`]).
pub async fn find_cli(harness: &Harness, env: &Environment, cx: &mut AsyncApp) -> Option<Cli> {
    harness.cli?;
    let id = harness.id.clone();
    let (harness, env) = (harness.clone(), env.clone());
    let found = cx
        .background_executor()
        .spawn(async move { harness.find_cli(&env) })
        .await;
    cx.update(|cx| {
        if cx.global::<AppState>().cli(&id) == found.as_ref() {
            return;
        }
        let clis = &mut cx.global_mut::<AppState>().clis;
        match &found {
            Some(cli) => {
                tracing::info!(harness = id, runs = %cli, own = cli.own.is_some(), "found its agent");
                clis.insert(id, cli.clone());
            }
            None => {
                clis.remove(&id);
            }
        }
        cx.refresh_windows();
    });
    found
}

/// Looks them all up, for the settings page.
pub fn look_up_clis(cx: &mut App) {
    let state = cx.global::<AppState>();
    let harnesses: Vec<Harness> = state
        .harnesses()
        .iter()
        .filter(|harness| harness.cli.is_some())
        .cloned()
        .collect();
    cx.spawn(async move |cx| {
        let env = environment(cx).await;
        for harness in harnesses {
            find_cli(&harness, &env, cx).await;
        }
    })
    .detach();
}

/// An agent's version with that of the agent behind it, such as
/// `0.118.1, Claude Code 2.1.358`.
fn full_version(version: Option<&str>, cli: Option<&Cli>) -> Option<String> {
    let version = version?;
    Some(match cli.filter(|cli| cli.version.is_some()) {
        Some(cli) => format!("{version}, {cli}"),
        None => version.to_string(),
    })
}

/// Saves an API key for `harness` in the credential store, in the
/// background (the store may ask the user to allow it), and records it.
pub fn save_api_key(
    harness: &str,
    variable: &str,
    key: String,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let (harness, variable) = (harness.to_string(), variable.to_string());
    cx.spawn(async move |cx| {
        let saved = cx
            .background_executor()
            .spawn({
                let (harness, variable) = (harness.clone(), variable.clone());
                async move { crate::secrets::save(&harness, &variable, key.trim()) }
            })
            .await;
        if saved.is_ok() {
            cx.update(|cx| {
                cx.global_mut::<AppState>()
                    .note_api_key(&harness, &variable, true)
            });
        }
        saved
    })
}

/// Forgets a harness's key, here and (in the background) in the
/// credential store.
pub fn forget_api_key(harness: &str, variable: &str, cx: &mut App) {
    cx.global_mut::<AppState>()
        .note_api_key(harness, variable, false);
    let (harness, variable) = (harness.to_string(), variable.to_string());
    cx.background_executor()
        .spawn(async move { crate::secrets::delete(&harness, &variable) })
        .detach();
}

/// The keys saved for `harness`, as environment variables, read from the
/// credential store in the background.
pub fn api_keys(harness: &str, cx: &App) -> Task<Vec<(String, String)>> {
    let variables = AppState::global(cx).api_key_variables(harness);
    let harness = harness.to_string();
    cx.background_executor().spawn(async move {
        variables
            .into_iter()
            .filter_map(|variable| {
                crate::secrets::load(&harness, &variable).map(|key| (variable, key))
            })
            .collect()
    })
}

/// Gives a launch the saved API keys, replacing variables of the same name.
pub fn with_api_keys(mut launch: AgentLaunch, keys: &[(String, String)]) -> AgentLaunch {
    for (variable, key) in keys {
        launch.env.retain(|(name, _)| name != variable);
        launch.env.push((variable.clone(), key.clone()));
    }
    launch
}

/// Starts `harness` in `root`, only to learn the settings it offers with
/// each of its models and its slash commands, when Helm hasn't seen them yet or not in this run; a
/// new thread shows them before its own agent starts with the first
/// message. Nothing is installed for it, and an agent that needs sign-in is
/// left alone until then. An adapter's agent can update itself while Helm
/// runs; it's learned again then.
pub fn learn_settings(harness: &Harness, root: &Path, cx: &mut App) {
    let state = cx.global_mut::<AppState>();
    if !state.needs_learning(&harness.id) {
        learn_if_updated(harness, root, cx);
        return;
    }
    if !state.learning.insert(harness.id.clone()) {
        return;
    }
    state.refreshed.insert(harness.id.clone());
    let (harness, root) = (harness.clone(), root.to_path_buf());
    cx.spawn(async move |cx| {
        let session = first_session(&harness, &root, cx).await;
        let agent = cx.update(|cx| {
            let state = cx.global_mut::<AppState>();
            state.learning.remove(&harness.id);
            let agent = session.map(|session| {
                let ready = session.ready;
                state.note_version(&harness.id, ready.agent.version.as_deref());
                state.remember_settings(&harness.id, &ready.config);
                state.remember_models(&harness.id, session.learned.models);
                state.note_sign_out(&harness.id, ready.agent.can_sign_out);
                state.note_images(&harness.id, ready.agent.takes_images);
                if let Some(commands) = &session.learned.commands {
                    state.note_commands(&harness.id, &root, commands);
                }
                (session.handle, session.outputs)
            });
            cx.refresh_windows();
            agent
        });
        // Its models don't wait for this: it may never list any.
        if let Some((handle, outputs)) = agent {
            learn_commands(&harness, &root, &outputs, cx).await;
            handle.shutdown();
        }
    })
    .detach();
    cx.refresh_windows();
}

/// Learns `harness`'s settings again if the agent behind it has changed
/// since they were learned.
fn learn_if_updated(harness: &Harness, root: &Path, cx: &mut App) {
    let state = cx.global::<AppState>();
    let Some(known) = state.cli(&harness.id).cloned() else {
        return;
    };
    let (harness, root) = (harness.clone(), root.to_path_buf());
    cx.spawn(async move |cx| {
        let env = environment(cx).await;
        if find_cli(&harness, &env, cx)
            .await
            .is_none_or(|cli| cli == known)
        {
            return;
        }
        cx.update(|cx| {
            cx.global_mut::<AppState>().refreshed.remove(&harness.id);
            learn_settings(&harness, &root, cx);
        });
    })
    .detach();
}

/// An agent started only to learn about it, still running.
struct FirstSession {
    ready: SessionReady,
    learned: Learned,
    handle: AgentHandle,
    outputs: Receiver<AgentOutput>,
}

/// Keeps the slash commands `harness` lists in `root` from now on, for a
/// moment: an agent can list some at once and the rest when it finds them.
async fn learn_commands(
    harness: &Harness,
    root: &Path,
    outputs: &Receiver<AgentOutput>,
    cx: &mut AsyncApp,
) {
    let mut timer = cx.background_executor().timer(COMMANDS_TIMEOUT).fuse();
    loop {
        let output = futures::select_biased! {
            output = outputs.recv().fuse() => output,
            _ = timer => return,
        };
        match output {
            Ok(AgentOutput::Events(events)) => {
                if let Some(commands) = offered_commands(&events) {
                    cx.update(|cx| {
                        let state = cx.global_mut::<AppState>();
                        state.note_commands(&harness.id, root, commands);
                    });
                }
            }
            Ok(AgentOutput::Failed { .. } | AgentOutput::Exited { .. }) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// Starts `harness` until its first session opens, and reports that and
/// what it offers with each of its models. It's left running.
async fn first_session(harness: &Harness, root: &Path, cx: &mut AsyncApp) -> Option<FirstSession> {
    let env = environment(cx).await;
    let mut launch = agent_launch(harness, &env, root).ok()?;
    if let Some(cli) = find_cli(harness, &env, cx).await {
        cli.give(&mut launch);
    }
    let keys = cx.update(|cx| api_keys(&harness.id, cx)).await;
    let setup = SessionSetup {
        api_keys: keys.iter().map(|(variable, _)| variable.clone()).collect(),
        ..SessionSetup::default()
    };
    let (handle, outputs, driver) =
        helm_acp::start(with_api_keys(launch, &keys), None, setup).ok()?;
    cx.background_executor().spawn(driver).detach();
    // An agent that never answers is stopped, which ends its outputs.
    let timer = cx.background_executor().timer(LEARN_TIMEOUT);
    cx.background_executor()
        .spawn({
            let handle = handle.clone();
            async move {
                timer.await;
                handle.shutdown();
            }
        })
        .detach();
    let mut commands = None;
    while let Ok(output) = outputs.recv().await {
        match output {
            AgentOutput::Ready(ready) => {
                let mut learned = helm_acp::learn_models(&handle, &outputs, &ready.config).await;
                learned.commands = learned.commands.or(commands);
                return Some(FirstSession {
                    ready,
                    learned,
                    handle,
                    outputs,
                });
            }
            AgentOutput::Events(events) => {
                if let Some(listed) = offered_commands(&events) {
                    commands = Some(listed.to_vec());
                }
            }
            AgentOutput::SignedIn => {}
            _ => break,
        }
    }
    handle.shutdown();
    None
}

/// Signs the user out of `harness`: Helm starts it on its own and asks it
/// to log out, so its next session asks the user to sign in again.
pub fn sign_out(harness: &Harness, cx: &mut App) -> Task<Result<SignOut, String>> {
    let harness = harness.clone();
    cx.spawn(async move |cx| {
        let env = environment(cx).await;
        let mut launch = agent_launch(&harness, &env, &std::env::temp_dir())
            .map_err(|_| format!("{} isn't installed.", harness.name))?;
        if let Some(cli) = find_cli(&harness, &env, cx).await {
            cli.give(&mut launch);
        }
        let signing_out = helm_acp::sign_out(launch).map_err(|error| error.to_string())?;
        let signing_out = cx.background_executor().spawn(signing_out);
        let timer = cx.background_executor().timer(LEARN_TIMEOUT);
        // Dropping the sign-out when it takes too long stops the agent.
        match futures::future::select(signing_out, timer).await {
            futures::future::Either::Left((outcome, _)) => outcome,
            futures::future::Either::Right(_) => Err(format!("{} didn't answer.", harness.name)),
        }
    })
}

/// What a launch runs, as people would type it: `claude-agent-acp`,
/// `npx @google/gemini-cli`.
fn launch_label(program: &std::path::Path, args: &[String]) -> String {
    let name = program
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let first = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .cloned()
        .unwrap_or_default();
    if matches!(name.as_str(), "npx" | "uvx") {
        format!("{name} {first}")
    } else {
        name
    }
}
