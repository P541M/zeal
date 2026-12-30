//! Model lists of the native API connections. They are separate from the CLI accounts:
//! keyed by provider, fed by the API key and base URL that turns use, and kept in
//! memory only.

use super::{SignInService, SignInState};
use crate::config::ZealConfig;
use crate::engine::SettingsChange;
use crate::health::NATIVE_PROVIDERS;
use crate::providers::ProviderId;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use zeal_llm::{LlmError, SecretString};
use zeal_protocol::{AdvertisedModel, BackendKind, LlmProviderKind, ModelCatalog, ProviderModels};
use zeal_tools::fs_tools::sha256_hex;

/// Used when a rate limited answer names no time.
const RETRY_AFTER_SECS: u64 = 60;

pub(super) struct ApiModels {
    /// Hash of the base URL and key. Never logged, sent or stored.
    connection: String,
    pub(super) catalog: Option<ModelCatalog>,
    pub(super) checking: bool,
    retry_at: Option<Instant>,
}

impl SignInState {
    /// Records the current connection of `provider`, or that it has none. Returns `true`
    /// if its models are to be fetched. A changed connection loses its list at once.
    pub(super) fn claim_api(
        &mut self,
        provider: LlmProviderKind,
        connection: Option<String>,
        all: bool,
    ) -> bool {
        let Some(connection) = connection else {
            self.api.remove(&provider);
            return false;
        };
        match self.api.get_mut(&provider) {
            Some(api) if api.connection == connection => {
                let fetch =
                    all && !api.checking && api.retry_at.is_none_or(|at| Instant::now() >= at);
                api.checking |= fetch;
                fetch
            }
            _ => {
                self.api.insert(
                    provider,
                    ApiModels {
                        connection,
                        catalog: None,
                        checking: true,
                        retry_at: None,
                    },
                );
                true
            }
        }
    }

    /// Applies the answer of a fetch, unless the connection changed while it ran.
    pub(super) fn finish_api(
        &mut self,
        provider: LlmProviderKind,
        connection: &str,
        result: Result<Vec<AdvertisedModel>, LlmError>,
    ) -> bool {
        let Some(api) = self
            .api
            .get_mut(&provider)
            .filter(|api| api.connection == connection)
        else {
            return false;
        };
        api.checking = false;
        api.retry_at = None;
        api.catalog = Some(match result {
            Ok(models) if models.is_empty() => ModelCatalog::Empty,
            Ok(mut models) => {
                // Without the prefix, a proxy's `llama-3` would route to another provider.
                for model in &mut models {
                    model.id = format!("{}/{}", provider.as_str(), model.id);
                }
                ModelCatalog::Live { models }
            }
            Err(LlmError::ApiStatus {
                status: 404 | 405 | 501,
                ..
            }) => ModelCatalog::Unsupported,
            Err(err) => {
                // A listing limit is not an inference limit, so turns do not cool down.
                if let LlmError::RateLimited {
                    retry_after_secs, ..
                } = err
                {
                    let secs = retry_after_secs.unwrap_or(RETRY_AFTER_SECS).min(86_400);
                    api.retry_at = Some(Instant::now() + Duration::from_secs(secs));
                }
                // Not "key rejected": a restricted key can run turns and not list.
                match api.catalog.take() {
                    Some(ModelCatalog::Live { models } | ModelCatalog::Stale { models }) => {
                        ModelCatalog::Stale { models }
                    }
                    _ => ModelCatalog::Failed,
                }
            }
        });
        true
    }

    pub(super) fn api_provider_models(&self) -> impl Iterator<Item = ProviderModels> + '_ {
        NATIVE_PROVIDERS.iter().filter_map(|&provider| {
            Some(ProviderModels {
                backend: BackendKind::Native,
                llm_provider: Some(provider),
                account: None,
                catalog: self.api.get(&provider)?.catalog.clone()?,
            })
        })
    }
}

/// The key and base URL that a turn of `provider` would use now.
fn connection_of(
    config: &ZealConfig,
    change: &SettingsChange,
    provider: LlmProviderKind,
) -> Option<(SecretString, Option<String>)> {
    if !config.providers.is_enabled(&ProviderId::Native(provider)) {
        return None;
    }
    let key = change
        .source
        .secrets()
        .get_api_key(provider)
        .inspect_err(
            |err| warn!(provider = provider.as_str(), error = %err, "could not read an API key"),
        )
        .ok()??;
    let base_url = match provider {
        LlmProviderKind::Anthropic => &config.llm.anthropic_base_url,
        LlmProviderKind::OpenAi => &config.llm.openai_base_url,
        LlmProviderKind::Gemini => &config.llm.gemini_base_url,
    };
    Some((key, base_url.clone()))
}

impl SignInService {
    /// Fetches the model lists of new or changed API connections, or of `all` of them,
    /// and drops the lists of removed ones. Blocks on the secret store.
    pub(in crate::engine) fn refresh_api_models(
        self: &Arc<Self>,
        change: &SettingsChange,
        all: bool,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        // Held from the key read to the claim, so a slower read of an old key cannot win.
        // Turns take the state lock, so the secret store is not read under it.
        let _refresh = self
            .api_refresh
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let config = self.live_config.current();
        let mut cleared = false;
        let mut fetches = Vec::new();
        for &provider in NATIVE_PROVIDERS {
            let found = connection_of(&config, change, provider);
            let connection = found.as_ref().map(|(key, base_url)| {
                let base_url = base_url.as_deref().unwrap_or_default();
                sha256_hex(format!("{base_url}\0{}", key.expose_secret()).as_bytes())
            });
            let mut state = self.lock_state();
            let listed = |state: &SignInState| {
                state
                    .api
                    .get(&provider)
                    .is_some_and(|api| api.catalog.is_some())
            };
            let had_list = listed(&state);
            let fetch = state.claim_api(provider, connection.clone(), all);
            cleared |= had_list && !listed(&state);
            if let (true, Some((key, base_url)), Some(connection)) = (fetch, found, connection) {
                fetches.push((provider, key, base_url, connection));
            }
        }
        if cleared {
            self.announce_models();
        }
        for (provider, key, base_url, connection) in fetches {
            let service = Arc::clone(self);
            let secrets = change.source.secrets();
            self.record_task(tokio::spawn(async move {
                let result = tokio::select! {
                    () = service.shutdown.cancelled() => return,
                    result = zeal_llm::list_models(provider, &key, base_url.as_deref()) => result,
                };
                match &result {
                    Ok(models) => debug!(
                        provider = provider.as_str(),
                        count = models.len(),
                        "listed API models"
                    ),
                    // No variant from a listing carries a body, URL or key.
                    Err(err) => debug!(
                        provider = provider.as_str(),
                        error = %err,
                        "could not list API models"
                    ),
                }
                {
                    let mut state = service.lock_state();
                    if state.finish_api(provider, &connection, result) {
                        service.send_models(&state);
                    }
                }
                // Also after a late answer: clients still wait for the check of a removed key.
                service.broadcast_health(Some(secrets)).await;
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> Vec<AdvertisedModel> {
        vec![AdvertisedModel {
            id: id.to_string(),
            display_name: id.to_string(),
            description: String::new(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_reasoning_effort: None,
            input_modalities: Vec::new(),
            context_window_tokens: None,
        }]
    }

    #[test]
    fn a_list_belongs_to_one_connection_and_survives_a_rate_limit() {
        let provider = LlmProviderKind::OpenAi;
        let ids = |state: &SignInState| -> Vec<String> {
            state
                .api_provider_models()
                .flat_map(|entry| match entry.catalog {
                    ModelCatalog::Live { models } => models.into_iter().map(|m| m.id).collect(),
                    ModelCatalog::Stale { models } => models
                        .into_iter()
                        .map(|m| format!("stale {}", m.id))
                        .collect(),
                    other => vec![format!("{other:?}")],
                })
                .collect()
        };
        let mut state = SignInState::default();
        // A base URL or a key change gives another hash.
        let (a, b) = (Some("a".to_string()), Some("b".to_string()));
        assert!(state.claim_api(provider, a.clone(), false));
        assert!(
            !state.claim_api(provider, a.clone(), true),
            "already checking"
        );
        assert!(state.finish_api(provider, "a", Ok(model("one"))));
        assert_eq!(ids(&state), ["openai/one"]);
        assert!(!state.claim_api(provider, a, false));

        assert!(state.claim_api(provider, b.clone(), false));
        assert!(ids(&state).is_empty());
        assert!(!state.finish_api(provider, "a", Ok(model("late"))));
        assert!(ids(&state).is_empty());
        assert!(state.finish_api(provider, "b", Ok(model("two"))));

        assert!(state.claim_api(provider, b.clone(), true));
        let limited = LlmError::RateLimited {
            retry_after_secs: None,
            message: String::new(),
        };
        assert!(state.finish_api(provider, "b", Err(limited)));
        assert_eq!(ids(&state), ["stale openai/two"]);
        assert!(!state.claim_api(provider, b.clone(), true), "rate limited");

        assert!(!state.claim_api(provider, None, true));
        assert!(ids(&state).is_empty());

        assert!(state.claim_api(provider, b, false));
        let missing = LlmError::ApiStatus {
            status: 404,
            body: String::new(),
        };
        assert!(state.finish_api(provider, "b", Err(missing)));
        assert_eq!(ids(&state), ["Unsupported"]);
    }
}
