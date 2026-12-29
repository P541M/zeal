//! Durable session pull request links, canonical validation, and read-only GitHub lookups.

use super::{CommandOutcome, CoreEngine, blocking};
use crate::CoreError;
use std::path::PathBuf;
use std::sync::Arc;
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
    _refresh: bool,
) -> Result<CommandOutcome, CoreError> {
    let store = Arc::clone(&engine.store);
    let sid = session_id.clone();
    let (session, links, discovery_enabled) = blocking(move || {
        let session = store.get_session(&sid)?;
        let links = store.list_session_pull_links(&sid)?;
        let discovery_enabled = store.get_session_pull_discovery(&sid)?;
        Ok((session, links, discovery_enabled))
    })
    .await?;

    let git_bin = engine.config().checkpoints.git_binary.clone();
    let ws_root = PathBuf::from(&session.workspace_root);
    let (origin, branch) = blocking(move || {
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
    .await?;

    let pulls: Vec<PullRecord> = links
        .into_iter()
        .map(|link| {
            let url = link.key.canonical_url();
            PullRecord {
                link,
                metadata: None,
                outcome: if origin.is_none() {
                    Some(PullLookupOutcome::NonGitHub)
                } else {
                    None
                },
                url,
            }
        })
        .collect();

    Ok(CommandOutcome::Direct(ServerEvent::SessionPulls {
        session_id,
        generation,
        discovery_enabled,
        origin,
        branch,
        pulls,
        suggestions: Vec::new(),
        discovery_outcome: None,
    }))
}
