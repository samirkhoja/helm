//! Process-wide state: the agent environment, the harness catalog and the
//! user's harness choices, and the store.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui_kit::{App, AsyncApp, Global};
use helm_harness::{
    Availability, Catalog, Environment, FetchOutcome, Harness, HarnessPrefs, RegistryCache,
    RegistryEntry, load_overrides, overrides_path, resolve_login_shell_env,
};
use helm_store::Store;

/// The setting that holds [`HarnessPrefs`].
const PREFS_KEY: &str = "harnesses";
/// How stale the registry copy may get before Helm checks it at startup.
const REGISTRY_MAX_AGE: Duration = Duration::from_secs(60 * 60);

pub struct AppState {
    /// The login-shell environment, resolved in the background at startup.
    env: Option<Environment>,
    catalog: Catalog,
    prefs: HarnessPrefs,
    /// What the pickers show: `catalog.listed(prefs)`.
    listed: Vec<Harness>,
    /// Availability per harness id (every harness Helm knows), once the
    /// environment is known.
    availability: HashMap<String, Availability>,
    /// Where threads are saved; `None` if the database could not be opened.
    store: Option<Store>,
    registry: Vec<RegistryEntry>,
    pub registry_checked: Option<SystemTime>,
    pub registry_refreshing: bool,
    pub registry_error: Option<String>,
    /// A problem reading `harnesses.json`.
    pub overrides_error: Option<String>,
    /// Harnesses being downloaded now.
    pub installing: HashSet<String>,
    /// The last install problem per harness.
    pub install_errors: HashMap<String, String>,
}

impl Global for AppState {}

impl AppState {
    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn env(&self) -> Option<&Environment> {
        self.env.as_ref()
    }

    /// The harnesses the pickers offer.
    pub fn harnesses(&self) -> &[Harness] {
        &self.listed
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

    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    pub fn availability(&self, id: &str) -> Option<&Availability> {
        self.availability.get(id)
    }

    /// The harness new threads start with: the user's default, else
    /// `HELM_HARNESS`, else the first one ready to run.
    pub fn default_harness(&self) -> Harness {
        let listed = |id: &str| self.listed.iter().find(|harness| harness.id == id);
        if let Some(harness) = self.prefs.default.as_deref().and_then(listed) {
            return harness.clone();
        }
        if let Ok(id) = std::env::var("HELM_HARNESS")
            && let Some(harness) = listed(&id).or_else(|| self.catalog.get(&id))
        {
            return harness.clone();
        }
        self.listed
            .iter()
            .find(|harness| {
                self.availability(&harness.id)
                    .is_some_and(Availability::is_ready)
            })
            .or_else(|| self.listed.first())
            .cloned()
            .unwrap_or_else(|| Harness::unknown("none"))
    }

    pub fn is_default(&self, id: &str) -> bool {
        self.default_harness().id == id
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
        self.availability = self
            .catalog
            .all()
            .iter()
            .map(|harness| (harness.id.clone(), harness.availability(env)))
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
        self.listed = self.catalog.listed(&self.prefs);
        self.recompute_availability();
    }

    fn save_prefs(&mut self) {
        self.listed = self.catalog.listed(&self.prefs);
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
        env: None,
        catalog: Catalog::default(),
        prefs,
        listed: Vec::new(),
        availability: HashMap::new(),
        store,
        registry: cached.entries,
        registry_checked: cached.checked_at,
        registry_refreshing: false,
        registry_error: None,
        overrides_error: None,
        installing: HashSet::new(),
        install_errors: HashMap::new(),
    };
    state.rebuild();
    let stale = state
        .registry_checked
        .and_then(|checked| checked.elapsed().ok())
        .is_none_or(|age| age > REGISTRY_MAX_AGE);
    cx.set_global(state);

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

/// Downloads a harness's pinned binary in the background.
pub fn install(id: &str, cx: &mut App) {
    let state = cx.global_mut::<AppState>();
    let Some(env) = state.env.clone() else {
        return;
    };
    let harness = state.harness_or_unknown(id);
    if !state.installing.insert(id.to_string()) {
        return;
    }
    state.install_errors.remove(id);
    cx.refresh_windows();
    let id = id.to_string();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = cx
            .background_executor()
            .spawn(async move { harness.install(&env) })
            .await;
        cx.update(|cx| {
            let state = cx.global_mut::<AppState>();
            state.installing.remove(&id);
            if let Err(error) = result {
                state.install_errors.insert(id.clone(), error);
            }
            state.recompute_availability();
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Helm's data folder (`HELM_DATA_DIR`, or the platform's config folder).
pub fn data_dir() -> Option<PathBuf> {
    Some(helm_store::default_path()?.parent()?.to_path_buf())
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
