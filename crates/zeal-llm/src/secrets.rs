//! OS Keychain and in-memory secret storage for direct LLM API keys.

use crate::LlmError;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use zeal_protocol::LlmProviderKind;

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

/// Abstraction for retrieving, storing, and removing LLM provider API keys.
pub trait SecretStore: Send + Sync {
    /// Looks up the API key for `provider`, returning `Ok(None)` if not configured.
    fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError>;

    /// Stores `key` for `provider`.
    fn set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError>;

    /// Deletes any stored key for `provider`.
    fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError>;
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
}
