//! Reactive per-backend rate-limit cooldown tracking and fallback routing (D13, D14).

use crate::config::{LiveConfig, RoutingConfig, ZealConfig};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use zeal_protocol::{BackendKind, ProviderHealthEntry, ProviderHealthStatus};

/// Default backends included in provider health snapshots.
pub const TRACKED_PROVIDERS: &[BackendKind] = &[
    BackendKind::Claude,
    BackendKind::Codex,
    BackendKind::Native,
    BackendKind::Acp,
];

/// Thread-safe reactive tracker recording per-backend rate-limit cooldown
/// windows and resolving fallback candidates along `[routing].fallback_order`.
pub struct RateLimitTracker {
    config: LiveConfig,
    cooldowns: Mutex<HashMap<BackendKind, i64>>,
}

impl RateLimitTracker {
    /// Creates a new [`RateLimitTracker`] using `config`.
    #[must_use]
    pub fn new(config: RoutingConfig) -> Self {
        let config = ZealConfig {
            routing: config,
            ..ZealConfig::default()
        };
        Self::with_live_config(config.into())
    }

    /// Creates a tracker that follows changes of `config` and keeps its cooldowns.
    #[must_use]
    pub fn with_live_config(config: LiveConfig) -> Self {
        Self {
            config,
            cooldowns: Mutex::new(HashMap::new()),
        }
    }

    /// Records a rate-limit cooldown for `backend`.
    ///
    /// Uses `reset_at_unix` when provided; otherwise adds
    /// `config.default_cooldown_secs` to `now_unix`.
    pub fn record_rate_limit(
        &self,
        backend: BackendKind,
        reset_at_unix: Option<i64>,
        now_unix: i64,
    ) {
        let fallback_secs =
            i64::try_from(self.config.current().routing.default_cooldown_secs).unwrap_or(300);
        let until = reset_at_unix.unwrap_or_else(|| now_unix.saturating_add(fallback_secs));
        if let Ok(mut map) = self.cooldowns.lock() {
            map.insert(backend, until);
        }
    }

    /// Returns the current [`ProviderHealthStatus`] for `backend` at `now_unix`,
    /// automatically clearing expired cooldown entries.
    #[must_use]
    pub fn status(&self, backend: BackendKind, now_unix: i64) -> ProviderHealthStatus {
        let Ok(mut map) = self.cooldowns.lock() else {
            return ProviderHealthStatus::Ready;
        };
        if let Some(&until) = map.get(&backend) {
            if until > now_unix {
                return ProviderHealthStatus::RateLimited {
                    reset_at_unix: Some(until),
                };
            }
            map.remove(&backend);
        }
        ProviderHealthStatus::Ready
    }

    /// Resolves the first non-rate-limited backend along `[preferred] + fallback_order`
    /// that is also present in `available`.
    ///
    /// Performs a single finite pass (never loops). Returns `Err(earliest_reset)`
    /// when every candidate is cooling down (or `Err(None)` if no candidate exists).
    pub fn resolve_available(
        &self,
        preferred: Option<BackendKind>,
        available: &[BackendKind],
        now_unix: i64,
    ) -> Result<BackendKind, Option<i64>> {
        let available_set: HashSet<BackendKind> = available.iter().copied().collect();
        let mut seen: HashSet<BackendKind> = HashSet::new();
        let mut candidates: Vec<BackendKind> = Vec::new();

        if let Some(pref) = preferred
            && available_set.contains(&pref)
            && seen.insert(pref)
        {
            candidates.push(pref);
        }
        for &backend in &self.config.current().routing.fallback_order {
            if available_set.contains(&backend) && seen.insert(backend) {
                candidates.push(backend);
            }
        }

        let mut earliest_reset: Option<i64> = None;
        for backend in candidates {
            match self.status(backend, now_unix) {
                ProviderHealthStatus::Ready | ProviderHealthStatus::ExecutableFound { .. } => {
                    return Ok(backend);
                }
                ProviderHealthStatus::RateLimited { reset_at_unix } => {
                    if let Some(ts) = reset_at_unix {
                        earliest_reset = Some(match earliest_reset {
                            Some(cur) => cur.min(ts),
                            None => ts,
                        });
                    }
                }
                ProviderHealthStatus::Unavailable { .. } => {}
            }
        }

        Err(earliest_reset)
    }

    /// [`Self::resolve_available`] among the backends that `enabled` allows.
    ///
    /// Turning a provider off never moves work to Native, which is billed per use: Native
    /// is taken only when it would have been chosen with every provider on. A configured
    /// default of Native does not count, because callers may prefer another backend.
    pub fn resolve_enabled(
        &self,
        preferred: Option<BackendKind>,
        available: &[BackendKind],
        enabled: impl Fn(BackendKind) -> bool,
        now_unix: i64,
    ) -> Result<BackendKind, Option<i64>> {
        let mut on: Vec<BackendKind> = available.iter().copied().filter(|b| enabled(*b)).collect();
        let chosen = self.resolve_available(preferred, &on, now_unix);
        if chosen != Ok(BackendKind::Native)
            || self.resolve_available(preferred, available, now_unix) == Ok(BackendKind::Native)
        {
            return chosen;
        }
        on.retain(|backend| *backend != BackendKind::Native);
        self.resolve_available(preferred, &on, now_unix)
    }

    /// Produces a [`ProviderHealthEntry`] snapshot for each backend in `available`.
    #[must_use]
    pub fn snapshot(&self, available: &[BackendKind], now_unix: i64) -> Vec<ProviderHealthEntry> {
        available
            .iter()
            .copied()
            .map(|backend| ProviderHealthEntry {
                backend,
                acp_agent: None,
                llm_provider: None,
                detail: None,
                status: self.status(backend, now_unix),
                sign_in: None,
                last_checked_at: now_unix,
            })
            .collect()
    }
}
