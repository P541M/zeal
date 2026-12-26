//! OS Keychain and in-memory secret storage for direct LLM API keys.

use crate::LlmError;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use zeal_protocol::{ApiKeySource, LlmProviderKind};

const KEYRING_SERVICE: &str = "zeal";

/// Wrapper around a sensitive credential string that always redacts itself
/// in [`fmt::Debug`] and [`fmt::Display`] output.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a raw secret value.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Exposes the underlying secret value for sending over authenticated channels.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Returns the environment variable name checked for `provider`.
#[must_use]
pub const fn provider_env_var(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "ANTHROPIC_API_KEY",
        LlmProviderKind::OpenAi => "OPENAI_API_KEY",
        LlmProviderKind::Gemini => "GEMINI_API_KEY",
    }
}

/// Abstraction for retrieving, storing, and removing LLM provider API keys
/// and named MCP/plugin secrets.
pub trait SecretStore: Send + Sync {
    /// Looks up the API key for `provider`, returning `Ok(None)` if not configured.
    fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError>;

    /// Stores `key` for `provider`.
    fn set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError>;

    /// Deletes any stored key for `provider`.
    fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError>;

    /// Tells where the API key for `provider` comes from, never the key itself.
    fn api_key_source(&self, provider: LlmProviderKind) -> Result<ApiKeySource, LlmError> {
        Ok(match self.get_api_key(provider)? {
            Some(_) => ApiKeySource::Keychain,
            None => ApiKeySource::None,
        })
    }

    /// Looks up a named secret (stored under keychain account `"mcp:<name>"`),
    /// returning `Ok(None)` if not configured.
    fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError>;

    /// Stores a named secret under keychain account `"mcp:<name>"`.
    fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError>;

    /// Deletes any stored named secret under keychain account `"mcp:<name>"`.
    fn delete_named(&self, name: &str) -> Result<(), LlmError>;
}

fn named_keyring_account(name: &str) -> Result<String, LlmError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(LlmError::Keyring(
            "secret name must not be empty".to_string(),
        ));
    }
    Ok(format!("mcp:{trimmed}"))
}

/// Default secret store backed by environment variables (checked first for CI/dev
/// convenience) and the OS Keychain (`keyring` crate).
#[derive(Debug, Default)]
pub struct KeyringSecretStore;

impl KeyringSecretStore {
    /// Creates a new [`KeyringSecretStore`].
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Reports where the active key for `provider` comes from (`Some("env")`,
    /// `Some("keychain")`, or `None`) without exposing the secret value.
    pub fn key_source(&self, provider: LlmProviderKind) -> Result<Option<&'static str>, LlmError> {
        if read_env_key(provider).is_some() {
            return Ok(Some("env"));
        }
        if read_keyring_key(provider)?.is_some() {
            return Ok(Some("keychain"));
        }
        Ok(None)
    }
}

impl SecretStore for KeyringSecretStore {
    fn api_key_source(&self, provider: LlmProviderKind) -> Result<ApiKeySource, LlmError> {
        Ok(match self.key_source(provider)? {
            Some("env") => ApiKeySource::Environment,
            Some(_) => ApiKeySource::Keychain,
            None => ApiKeySource::None,
        })
    }

    fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
        if let Some(env_val) = read_env_key(provider) {
            return Ok(Some(env_val));
        }
        read_keyring_key(provider)
    }

    fn set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, provider.as_str())
            .map_err(|err| LlmError::Keyring(err.to_string()))?;
        entry
            .set_password(key.expose_secret())
            .map_err(|err| LlmError::Keyring(err.to_string()))
    }

    fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, provider.as_str())
            .map_err(|err| LlmError::Keyring(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(LlmError::Keyring(err.to_string())),
        }
    }

    fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
        let account = named_keyring_account(name)?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, &account)
            .map_err(|err| LlmError::Keyring(err.to_string()))?;
        match entry.get_password() {
            Ok(pw) => {
                let trimmed = pw.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(SecretString::new(trimmed.to_string())))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(LlmError::Keyring(err.to_string())),
        }
    }

    fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
        let account = named_keyring_account(name)?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, &account)
            .map_err(|err| LlmError::Keyring(err.to_string()))?;
        entry
            .set_password(value.expose_secret())
            .map_err(|err| LlmError::Keyring(err.to_string()))
    }

    fn delete_named(&self, name: &str) -> Result<(), LlmError> {
        let account = named_keyring_account(name)?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, &account)
            .map_err(|err| LlmError::Keyring(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(LlmError::Keyring(err.to_string())),
        }
    }
}

fn read_env_key(provider: LlmProviderKind) -> Option<SecretString> {
    let var = provider_env_var(provider);
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(SecretString::new)
}

fn read_keyring_key(provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, provider.as_str())
        .map_err(|err| LlmError::Keyring(err.to_string()))?;
    match entry.get_password() {
        Ok(pw) => {
            let trimmed = pw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(SecretString::new(trimmed.to_string())))
            }
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(LlmError::Keyring(err.to_string())),
    }
}

/// Deterministic in-memory [`SecretStore`] used in unit and integration tests.
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    keys: Mutex<HashMap<LlmProviderKind, SecretString>>,
    named: Mutex<HashMap<String, SecretString>>,
}

impl InMemorySecretStore {
    /// Creates an empty [`InMemorySecretStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
        let guard = self
            .keys
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        Ok(guard.get(&provider).cloned())
    }

    fn set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError> {
        let mut guard = self
            .keys
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        guard.insert(provider, key.clone());
        Ok(())
    }

    fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
        let mut guard = self
            .keys
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        guard.remove(&provider);
        Ok(())
    }

    fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
        let key = named_keyring_account(name)?;
        let guard = self
            .named
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        Ok(guard.get(&key).cloned())
    }

    fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
        let key = named_keyring_account(name)?;
        let mut guard = self
            .named
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        guard.insert(key, value.clone());
        Ok(())
    }

    fn delete_named(&self, name: &str) -> Result<(), LlmError> {
        let key = named_keyring_account(name)?;
        let mut guard = self
            .named
            .lock()
            .map_err(|_| LlmError::Keyring("secret store mutex poisoned".to_string()))?;
        guard.remove(&key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_secrets_do_not_collide_with_provider_keys() {
        let store = InMemorySecretStore::new();
        let provider_key = SecretString::new("provider-anthropic-key".to_string());
        let named_secret = SecretString::new("mcp-named-anthropic-secret".to_string());

        store
            .set_api_key(LlmProviderKind::Anthropic, &provider_key)
            .expect("set provider key");
        store
            .set_named("anthropic", &named_secret)
            .expect("set named secret");

        assert_eq!(
            store
                .get_api_key(LlmProviderKind::Anthropic)
                .expect("get provider key"),
            Some(provider_key.clone())
        );
        assert_eq!(
            store.get_named("anthropic").expect("get named secret"),
            Some(named_secret)
        );

        store.delete_named("anthropic").expect("delete named");
        assert_eq!(store.get_named("anthropic").expect("get named"), None);
        assert_eq!(
            store
                .get_api_key(LlmProviderKind::Anthropic)
                .expect("provider key intact"),
            Some(provider_key)
        );

        assert_eq!(named_keyring_account("anthropic").unwrap(), "mcp:anthropic");
        assert_ne!(
            named_keyring_account("anthropic").unwrap(),
            LlmProviderKind::Anthropic.as_str()
        );
    }
}
