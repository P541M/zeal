//! Durable session pull request links, canonical validation, and read-only GitHub lookups.

use super::{CommandOutcome, CoreEngine, blocking};
use crate::CoreError;
use crate::trust::WorkspaceTrust;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::{
    EventEnvelope, PullKey, PullLookupOutcome, PullRecord, PullSource, ServerEvent,
};
use zeal_workspace::{find_git, github_origin, workspace_git_info};

/// Broadcasts the authoritative PR link list and discovery consent as a non-persisted
/// global privileged event so all attached UIs stay in sync without duplicating cards.
pub(super) fn broadcast_pulls_updated(
    engine: &CoreEngine,
    session_id: String,
    links: Vec<zeal_protocol::PullLink>,
    discovery_enabled: bool,
) {
    let _ = engine.tx.send(EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::SessionPullsUpdated {
            session_id,
            links,
            discovery_enabled,
        },
    });
}

/// Extracts a validated [`PullKey`] from a structured GitHub MCP PR creation tool
/// result when the created PR's base repository matches `expected_origin`.
///
/// Opaque shell commands and non-matching repositories always return `None`.
#[must_use]
pub fn extract_created_pull(
    tool_name: &str,
    result_json: &Value,
    expected_origin: (&str, &str),
) -> Option<PullKey> {
    if !matches!(
        tool_name,
        "mcp__github__create_pull_request" | "create_pull_request"
    ) {
        return None;
    }
    let number = result_json
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)?;
    let base_repo = result_json.pointer("/base/repo")?;
    let (owner, repo) = if let Some(full) = base_repo.get("full_name").and_then(Value::as_str) {
        full.split_once('/')?
    } else {
        (
            base_repo.pointer("/owner/login").and_then(Value::as_str)?,
            base_repo.get("name").and_then(Value::as_str)?,
        )
    };
    if !owner.eq_ignore_ascii_case(expected_origin.0)
        || !repo.eq_ignore_ascii_case(expected_origin.1)
    {
        return None;
    }
    (PullKey {
        owner: expected_origin.0.to_string(),
        repo: expected_origin.1.to_string(),
        number,
    })
    .validated()
}

pub(super) async fn handle_set_session_pull(
    engine: &CoreEngine,
    session_id: String,
    key: PullKey,
    linked: bool,
    source: Option<PullSource>,
) -> Result<CommandOutcome, CoreError> {
    let Some(valid_key) = key.validated() else {
        return Ok(CommandOutcome::Rejected {
            reason: "invalid pull request identity; expected valid GitHub owner/repo and positive PR number".to_string(),
        });
    };
    let store = Arc::clone(&engine.store);
    let sid = session_id.clone();
    let link_source = source.unwrap_or(PullSource::Manual);
    let (links, discovery_enabled) =
        blocking(move || store.set_session_pull_link(&sid, &valid_key, linked, link_source))
            .await?;
    broadcast_pulls_updated(engine, session_id.clone(), links, discovery_enabled);
    Ok(CommandOutcome::Accepted {
        session_id: Some(session_id),
    })
}

pub(super) async fn handle_set_pull_discovery(
    engine: &CoreEngine,
    session_id: String,
    enabled: bool,
) -> Result<CommandOutcome, CoreError> {
    let store = Arc::clone(&engine.store);
    let sid = session_id.clone();
    let (links, discovery_enabled) =
        blocking(move || store.set_session_pull_discovery(&sid, enabled)).await?;
    broadcast_pulls_updated(engine, session_id.clone(), links, discovery_enabled);
    Ok(CommandOutcome::Accepted {
        session_id: Some(session_id),
    })
}

pub(super) async fn handle_get_session_pulls(
    engine: &CoreEngine,
    session_id: String,
    generation: u64,
    refresh: bool,
) -> Result<CommandOutcome, CoreError> {
    let store = Arc::clone(&engine.store);
    let sid = session_id.clone();
    let (session, links, discovery_enabled, trust) = blocking(move || {
        let session = store.get_session(&sid)?;
        let links = store.list_session_pull_links(&sid)?;
        let discovery_enabled = store.get_session_pull_discovery(&sid)?;
        let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
        Ok((session, links, discovery_enabled, trust))
    })
    .await?;

    let git_bin = engine.config().checkpoints.git_binary.clone();
    let (origin, branch) = match engine.resolve_session_worktree(&session).await {
        Ok(Some((effective_dir, wt_use))) => {
            blocking(move || {
                let _hold = wt_use;
                if !effective_dir.is_dir() {
                    return Ok((None, None));
                }
                let Ok(git) = find_git(git_bin.as_deref(), &effective_dir) else {
                    return Ok((None, None));
                };
                let (is_repo, branch) = workspace_git_info(&git, &effective_dir);
                if !is_repo {
                    return Ok((None, None));
                }
                let origin = github_origin(&git, &effective_dir).ok().flatten();
                Ok((origin, branch))
            })
            .await?
        }
        Ok(None) => {
            let ws_root = PathBuf::from(&session.workspace_root);
            blocking(move || {
                if !ws_root.is_dir() {
                    return Ok((None, None));
                }
                let Ok(git) = find_git(git_bin.as_deref(), &ws_root) else {
                    return Ok((None, None));
                };
                let (is_repo, branch) = workspace_git_info(&git, &ws_root);
                if !is_repo {
                    return Ok((None, None));
                }
                let origin = github_origin(&git, &ws_root).ok().flatten();
                Ok((origin, branch))
            })
            .await?
        }
        // Fail closed when an active worktree is missing or being removed so we never
        // discover PRs against the local checkout's branch instead.
        Err(_) => (None, None),
    };

    let (pulls, suggestions, discovery_outcome) = if let Some(extensions) = &engine.extensions {
        let cancel = CancellationToken::new();
        let res = extensions
            .read_session_pulls(
                &trust,
                origin.as_ref(),
                branch.as_deref(),
                &links,
                discovery_enabled,
                refresh,
                &cancel,
            )
            .await;
        (res.pulls, res.suggestions, res.discovery_outcome)
    } else {
        let pulls: Vec<PullRecord> = links
            .into_iter()
            .map(|link| {
                let url = link.key.canonical_url();
                PullRecord {
                    link,
                    metadata: None,
                    outcome: Some(if origin.is_none() {
                        PullLookupOutcome::NonGitHub
                    } else {
                        PullLookupOutcome::Disabled
                    }),
                    url,
                }
            })
            .collect();
        (
            pulls,
            Vec::new(),
            discovery_enabled.then_some(PullLookupOutcome::Disabled),
        )
    };

    Ok(CommandOutcome::Direct(ServerEvent::SessionPulls {
        session_id,
        generation,
        discovery_enabled,
        origin,
        branch,
        pulls,
        suggestions,
        discovery_outcome,
    }))
}
