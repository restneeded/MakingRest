//! Saved model keys.
//!
//! A key is looked up in this order: the provider's environment variable, then the key
//! saved for that provider in the system key store. On Windows the store is Credential
//! Manager, with one generic credential per provider named `MakingRest/<provider>`.
//! Elsewhere there is no store yet, so keys come from the environment only. With
//! `MAKINGREST_KEY_STORE=none` set, keys come from the environment only everywhere: the
//! command-line tests use it so that keys saved on the machine do not change what they see.
//!
//! Keys never go into the config file, logs, or run files. Nothing here prints one.

use crate::config::Config;
use crate::registry::PRESETS;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Prefix of the Credential Manager target names.
pub const TARGET_PREFIX: &str = "MakingRest/";

pub trait KeyStore: Send + Sync {
    /// The saved key for a provider, if any.
    fn get(&self, provider: &str) -> Result<Option<String>, String>;
    fn set(&self, provider: &str, key: &str) -> Result<(), String>;
    /// Removing a key that is not saved is not an error.
    fn remove(&self, provider: &str) -> Result<(), String>;
    /// Where keys are kept, for messages, such as `Windows Credential Manager`.
    fn describe(&self) -> &'static str;
    /// Whether keys can be saved at all.
    fn can_save(&self) -> bool {
        true
    }
}

/// No store: keys come from the environment only.
pub struct EnvOnly;

impl KeyStore for EnvOnly {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        Err(
            "this platform has no key store yet. Set the provider's environment variable instead"
                .into(),
        )
    }
    fn remove(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn describe(&self) -> &'static str {
        "environment variables only"
    }
    fn can_save(&self) -> bool {
        false
    }
}

/// A store in memory, for tests.
#[derive(Default)]
pub struct MemoryKeyStore {
    keys: Mutex<BTreeMap<String, String>>,
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, provider: &str) -> Result<Option<String>, String> {
        Ok(self.keys.lock().unwrap().get(provider).cloned())
    }
    fn set(&self, provider: &str, key: &str) -> Result<(), String> {
        self.keys
            .lock()
            .unwrap()
            .insert(provider.to_string(), key.to_string());
        Ok(())
    }
    fn remove(&self, provider: &str) -> Result<(), String> {
        self.keys.lock().unwrap().remove(provider);
        Ok(())
    }
    fn describe(&self) -> &'static str {
        "memory"
    }
}

#[cfg(windows)]
mod windows_store {
    use super::{KeyStore, TARGET_PREFIX};
    use keyring::Entry;

    /// Windows Credential Manager, one generic credential per provider.
    pub struct CredentialManager;

    fn entry(provider: &str) -> Result<Entry, String> {
        Entry::new_with_target(
            &format!("{TARGET_PREFIX}{provider}"),
            "MakingRest",
            provider,
        )
        .map_err(|e| format!("Credential Manager: {e}"))
    }

    impl KeyStore for CredentialManager {
        fn get(&self, provider: &str) -> Result<Option<String>, String> {
            match entry(provider)?.get_password() {
                Ok(key) => Ok(Some(key)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(format!("Credential Manager: {e}")),
            }
        }
        fn set(&self, provider: &str, key: &str) -> Result<(), String> {
            entry(provider)?
                .set_password(key)
                .map_err(|e| format!("Credential Manager: {e}"))
        }
        fn remove(&self, provider: &str) -> Result<(), String> {
            match entry(provider)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(format!("Credential Manager: {e}")),
            }
        }
        fn describe(&self) -> &'static str {
            "Windows Credential Manager"
        }
    }
}

/// The key store for this platform, or none when `MAKINGREST_KEY_STORE` is `none`.
pub fn system_store() -> Box<dyn KeyStore> {
    if std::env::var("MAKINGREST_KEY_STORE").is_ok_and(|v| v == "none") {
        return Box::new(EnvOnly);
    }
    #[cfg(windows)]
    {
        Box::new(windows_store::CredentialManager)
    }
    #[cfg(not(windows))]
    {
        Box::new(EnvOnly)
    }
}

/// Search services that take an optional key for the research tools. They are saved the
/// same way as model keys, under the name shown here.
pub const SEARCH_SERVICES: [(&str, &str); 2] =
    [("brave", "BRAVE_API_KEY"), ("tavily", "TAVILY_API_KEY")];

/// The GitHub token for the `github` tool and its name in the key store. `GH_TOKEN`, which
/// the `gh` command line uses, is read too.
pub const GITHUB_SERVICE: (&str, &str) = ("github", "GITHUB_TOKEN");

/// The key variable each provider uses, from the presets and the config file. The search
/// services for the research tools, and GitHub, are listed too.
pub fn key_vars(config: &Config) -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = PRESETS
        .iter()
        .filter_map(|p| Some((p.name.to_string(), p.api_key_env?.to_string())))
        .collect();
    for (name, var) in SEARCH_SERVICES.into_iter().chain([GITHUB_SERVICE]) {
        vars.entry(name.to_string())
            .or_insert_with(|| var.to_string());
    }
    for (name, entry) in &config.providers {
        if let Some(var) = &entry.api_key_env {
            vars.insert(name.clone(), var.clone());
        }
    }
    vars
}

/// A lookup for the registry: environment first, then, when the name is a provider's key
/// variable, the key saved for that provider. Other names, such as base URL variables,
/// come from the environment only.
pub fn lookup<'a>(
    config: &Config,
    store: &'a dyn KeyStore,
    env: &'a dyn Fn(&str) -> Option<String>,
) -> impl Fn(&str) -> Option<String> + 'a {
    let vars = key_vars(config);
    move |name: &str| {
        if let Some(value) = env(name).filter(|v| !v.trim().is_empty()) {
            return Some(value);
        }
        vars.iter()
            .filter(|(_, var)| var.as_str() == name)
            .find_map(|(provider, _)| store.get(provider).ok().flatten())
            .filter(|v| !v.trim().is_empty())
    }
}

/// Where a provider's key would come from right now. Never carries the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Saved,
    Missing,
}

pub fn key_source(
    var: &str,
    provider: &str,
    store: &dyn KeyStore,
    env: &dyn Fn(&str) -> Option<String>,
) -> KeySource {
    if env(var).is_some_and(|v| !v.trim().is_empty()) {
        KeySource::Environment
    } else if store
        .get(provider)
        .ok()
        .flatten()
        .is_some_and(|v| !v.trim().is_empty())
    {
        KeySource::Saved
    } else {
        KeySource::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{self, Overrides};

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn environment_wins_then_the_saved_key() {
        let store = MemoryKeyStore::default();
        store.set("openrouter", "saved-value").unwrap();
        let config = Config::default();
        let env_set = |name: &str| (name == "OPENROUTER_API_KEY").then(|| "env-value".to_string());
        let with_env = lookup(&config, &store, &env_set);
        assert_eq!(with_env("OPENROUTER_API_KEY").as_deref(), Some("env-value"));
        let without_env = lookup(&config, &store, &no_env);
        assert_eq!(
            without_env("OPENROUTER_API_KEY").as_deref(),
            Some("saved-value")
        );
        assert_eq!(without_env("ANTHROPIC_API_KEY"), None);
        assert_eq!(without_env("MAKINGREST_OPENROUTER_BASE_URL"), None);
        assert_eq!(
            key_source("OPENROUTER_API_KEY", "openrouter", &store, &env_set),
            KeySource::Environment
        );
        assert_eq!(
            key_source("OPENROUTER_API_KEY", "openrouter", &store, &no_env),
            KeySource::Saved
        );
        store.remove("openrouter").unwrap();
        assert_eq!(
            key_source("OPENROUTER_API_KEY", "openrouter", &store, &no_env),
            KeySource::Missing
        );
    }

    #[test]
    fn saved_keys_reach_providers_from_the_config_file() {
        let config = Config::parse(
            "[providers.lab]\nbase_url = \"http://lab.example/v1\"\napi_key_env = \"LAB_KEY\"\n",
        )
        .unwrap();
        let store = MemoryKeyStore::default();
        let env = lookup(&config, &store, &no_env);
        assert!(registry::resolve("lab:m", &config, &env, &Overrides::default()).is_err());
        store.set("lab", "saved-value").unwrap();
        let env = lookup(&config, &store, &no_env);
        let resolved = registry::resolve("lab:m", &config, &env, &Overrides::default()).unwrap();
        assert!(resolved.settings.api_key.is_some());
        assert!(!format!("{:?}", resolved.settings).contains("saved-value"));
    }

    #[test]
    fn env_only_cannot_save() {
        assert!(!EnvOnly.can_save());
        assert!(EnvOnly.set("openai", "x").is_err());
        assert_eq!(EnvOnly.get("openai").unwrap(), None);
    }
}
