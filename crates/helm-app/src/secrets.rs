//! API keys for agents, kept in the operating system's credential store
//! (the Keychain on macOS), never in Helm's database or files. Helm's
//! settings only record *which* keys exist, so listing them never touches
//! the store.

const SERVICE: &str = "Helm agent API keys";

type Memory = std::sync::Mutex<std::collections::HashMap<String, String>>;

/// Development builds only: `HELM_SECRETS_IN_MEMORY=1` keeps keys in memory
/// for this run, for demos that mustn't touch the real credential store.
#[cfg(feature = "dev-tools")]
fn memory() -> Option<&'static Memory> {
    static MEMORY: std::sync::LazyLock<Memory> = std::sync::LazyLock::new(Default::default);
    std::env::var("HELM_SECRETS_IN_MEMORY")
        .is_ok_and(|value| value == "1")
        .then(|| &*MEMORY)
}

#[cfg(not(feature = "dev-tools"))]
fn memory() -> Option<&'static Memory> {
    None
}

/// The credential store's name for a harness's key; also how Helm's
/// settings record that the key exists.
pub fn account(harness: &str, variable: &str) -> String {
    format!("{harness}/{variable}")
}

fn entry(harness: &str, variable: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, &account(harness, variable)).map_err(|error| error.to_string())
}

/// Saves a key. Blocking: the store may ask the user to allow it.
pub fn save(harness: &str, variable: &str, value: &str) -> Result<(), String> {
    if let Some(memory) = memory() {
        let mut memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        memory.insert(account(harness, variable), value.to_string());
        return Ok(());
    }
    entry(harness, variable)?
        .set_password(value)
        .map_err(|error| format!("couldn't save the key: {error}"))
}

/// The saved key, if there is one. Blocking.
pub fn load(harness: &str, variable: &str) -> Option<String> {
    if let Some(memory) = memory() {
        let memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        return memory.get(&account(harness, variable)).cloned();
    }
    entry(harness, variable).ok()?.get_password().ok()
}

/// Forgets a key. Blocking.
pub fn delete(harness: &str, variable: &str) {
    if let Some(memory) = memory() {
        let mut memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        memory.remove(&account(harness, variable));
        return;
    }
    if let Ok(entry) = entry(harness, variable) {
        let _ = entry.delete_credential();
    }
}
