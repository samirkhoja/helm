//! Secrets kept in the operating system's credential store (the Keychain on
//! macOS), never in Helm's database or files: API keys for agents, and the
//! keys remote access uses. Helm's settings only record *which* API keys
//! exist, so listing them never touches the store.

const API_KEYS: &str = "Helm agent API keys";
const REMOTE_ACCESS: &str = "Helm remote access";
/// All of remote access's keys are one entry, so the store asks the user
/// about them once.
const REMOTE_ACCOUNT: &str = "keys";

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

fn entry(service: &str, account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(service, account).map_err(|error| error.to_string())
}

fn save_in(service: &str, account: &str, value: &str) -> Result<(), String> {
    if let Some(memory) = memory() {
        let mut memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        memory.insert(format!("{service}/{account}"), value.to_string());
        return Ok(());
    }
    entry(service, account)?
        .set_password(value)
        .map_err(|error| format!("couldn't save the key: {error}"))
}

/// `None` when there is no such secret; an error when the store wouldn't say.
fn load_from(service: &str, account: &str) -> Result<Option<String>, String> {
    if let Some(memory) = memory() {
        let memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        return Ok(memory.get(&format!("{service}/{account}")).cloned());
    }
    match entry(service, account)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(format!("couldn't read the key: {error}")),
    }
}

fn delete_from(service: &str, account: &str) {
    if let Some(memory) = memory() {
        let mut memory = memory.lock().unwrap_or_else(|error| error.into_inner());
        memory.remove(&format!("{service}/{account}"));
        return;
    }
    if let Ok(entry) = entry(service, account) {
        let _ = entry.delete_credential();
    }
}

/// Saves a key. Blocking: the store may ask the user to allow it.
pub fn save(harness: &str, variable: &str, value: &str) -> Result<(), String> {
    save_in(API_KEYS, &account(harness, variable), value)
}

/// The saved key, if there is one. Blocking.
pub fn load(harness: &str, variable: &str) -> Option<String> {
    load_from(API_KEYS, &account(harness, variable))
        .ok()
        .flatten()
}

/// Forgets a key. Blocking.
pub fn delete(harness: &str, variable: &str) {
    delete_from(API_KEYS, &account(harness, variable));
}

/// Saves the keys remote access uses, as text. Blocking.
pub fn save_remote_keys(keys: &str) -> Result<(), String> {
    save_in(REMOTE_ACCESS, REMOTE_ACCOUNT, keys)
}

/// The keys remote access uses. Blocking. An error isn't "none yet": making
/// new ones then would unpair every phone.
pub fn load_remote_keys() -> Result<Option<String>, String> {
    load_from(REMOTE_ACCESS, REMOTE_ACCOUNT)
}
