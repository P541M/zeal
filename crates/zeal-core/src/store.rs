use crate::CoreError;
use crate::acl::restrict_path_to_owner;
use crate::permissions::redact_secrets;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
use zeal_protocol::{AutonomyMode, EventEnvelope, PermissionDecision, ServerEvent};

/// Persisted metadata for a Zeal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub workspace_id: String,
    pub title: String,
    pub autonomy_mode: AutonomyMode,
    pub created_at: i64,
}

/// Persisted redacted audit record for a tool permission decision (§11.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAuditRecord {
    pub id: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub backend: String,
    pub tool_name: String,
    pub args_json: String,
    pub decision: PermissionDecision,
    pub rule_matched: String,
    pub decided_by: String,
    pub created_at: i64,
}

/// SQLite-backed append-only event store and session metadata repository.
pub struct EventStore {
    conn: Mutex<Connection>,
}

impl EventStore {
    /// Opens (or creates) the SQLite event store at `db_path`.
    ///
    /// Creates parent directories if missing, enables WAL mode and foreign key
    /// enforcement, restricts `db_path` to the current user, and initializes
    /// the core schema (`workspaces`, `sessions`, `events`).
    pub fn open(db_path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| CoreError::Io {
                path: Some(parent.to_path_buf()),
                source,
            })?;
        }

        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        restrict_path_to_owner(db_path)?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workspaces (
                id TEXT PRIMARY KEY,
                root_path TEXT NOT NULL UNIQUE,
                shadow_repo_path TEXT,
                trusted INTEGER NOT NULL DEFAULT 0,
                trusted_config_sha256 TEXT,
                trusted_at INTEGER,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL REFERENCES workspaces(id),
                title TEXT NOT NULL,
                autonomy_mode TEXT NOT NULL,
                active_backend TEXT,
                pinned_context_json TEXT,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS events (
                session_id TEXT NOT NULL REFERENCES sessions(id),
                seq INTEGER NOT NULL,
                agent_id TEXT,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                superseded_by_checkpoint_id TEXT,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, seq)
            );

            CREATE TABLE IF NOT EXISTS permission_audit (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                agent_id TEXT,
                backend TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                args_json TEXT NOT NULL,
                decision TEXT NOT NULL,
                rule_matched TEXT NOT NULL,
                decided_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Creates a new session associated with `workspace_root`, creating the
    /// workspace record if it does not yet exist.
    pub fn create_session(
        &self,
        workspace_root: &str,
        title: Option<&str>,
    ) -> Result<SessionRecord, CoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_unix_secs();

        let existing_ws: Option<String> = tx
            .query_row(
                "SELECT id FROM workspaces WHERE root_path = ?1",
                params![workspace_root],
                |row| row.get(0),
            )
            .optional()?;

        let workspace_id = match existing_ws {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO workspaces (id, root_path, trusted, created_at)
                     VALUES (?1, ?2, 0, ?3)",
                    params![id, workspace_root, now],
                )?;
                id
            }
        };

        let session_id = Uuid::new_v4().to_string();
        let resolved_title = title.unwrap_or("Untitled session").to_string();
        let autonomy_mode = AutonomyMode::Supervised;

        tx.execute(
            "INSERT INTO sessions (id, workspace_id, title, autonomy_mode, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                session_id,
                workspace_id,
                resolved_title,
                autonomy_mode_to_str(autonomy_mode),
                now
            ],
        )?;

        tx.commit()?;

        Ok(SessionRecord {
            id: session_id,
            workspace_id,
            title: resolved_title,
            autonomy_mode,
            created_at: now,
        })
    }

    /// Appends `event` to `session_id` inside an `IMMEDIATE` transaction,
    /// assigning the next strictly monotonic per-session `seq`.
    pub fn append_event(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        event: &ServerEvent,
    ) -> Result<EventEnvelope, CoreError> {
        let payload_json = serde_json::to_string(event)?;
        let event_type = server_event_type(event);
        let now = now_unix_secs();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let session_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;

        if session_exists.is_none() {
            return Err(CoreError::SessionNotFound(session_id.to_string()));
        }

        let next_seq_i64: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;

        let seq = u64::try_from(next_seq_i64).map_err(|_| {
            CoreError::InvalidData(format!("invalid negative event sequence: {next_seq_i64}"))
        })?;

        tx.execute(
            "INSERT INTO events (session_id, seq, agent_id, event_type, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                next_seq_i64,
                agent_id,
                event_type,
                payload_json,
                now
            ],
        )?;

        tx.commit()?;

        Ok(EventEnvelope {
            session_id: session_id.to_string(),
            seq,
            event: event.clone(),
        })
    }

    /// Returns all persisted events for `session_id` with `seq > last_seen_seq`
    /// in ascending `seq` order.
    pub fn events_since(
        &self,
        session_id: &str,
        last_seen_seq: u64,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        let since_i64 = i64::try_from(last_seen_seq).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT session_id, seq, payload_json
             FROM events
             WHERE session_id = ?1 AND seq > ?2
             ORDER BY seq ASC",
        )?;

        let rows = stmt.query_map(params![session_id, since_i64], |row| {
            let sid: String = row.get(0)?;
            let seq_i64: i64 = row.get(1)?;
            let payload_json: String = row.get(2)?;
            Ok((sid, seq_i64, payload_json))
        })?;

        let mut envelopes = Vec::new();
        for row in rows {
            let (sid, seq_i64, payload_json) = row?;
            let seq = u64::try_from(seq_i64).map_err(|_| {
                CoreError::InvalidData(format!("invalid negative event sequence: {seq_i64}"))
            })?;
            let event: ServerEvent = serde_json::from_str(&payload_json)?;
            envelopes.push(EventEnvelope {
                session_id: sid,
                seq,
                event,
            });
        }

        Ok(envelopes)
    }

    /// Lists all persisted sessions ordered by creation time.
    pub fn list_sessions(&self) -> Result<Vec<SessionRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, title, autonomy_mode, created_at
             FROM sessions
             ORDER BY created_at ASC, id ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let workspace_id: String = row.get(1)?;
            let title: String = row.get(2)?;
            let mode_str: String = row.get(3)?;
            let created_at: i64 = row.get(4)?;
            Ok((id, workspace_id, title, mode_str, created_at))
        })?;

        let mut sessions = Vec::new();
        for row in rows {
            let (id, workspace_id, title, mode_str, created_at) = row?;
            let autonomy_mode = autonomy_mode_from_str(&mode_str)?;
            sessions.push(SessionRecord {
                id,
                workspace_id,
                title,
                autonomy_mode,
                created_at,
            });
        }

        Ok(sessions)
    }

    /// Updates the persisted [`AutonomyMode`] for `session_id`.
    pub fn update_autonomy_mode(
        &self,
        session_id: &str,
        mode: AutonomyMode,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE sessions SET autonomy_mode = ?1 WHERE id = ?2",
            params![autonomy_mode_to_str(mode), session_id],
        )?;
        if updated == 0 {
            return Err(CoreError::SessionNotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// Persists a permission audit entry after redacting secrets in `args_json`.
    pub fn record_permission_audit(&self, entry: &PermissionAuditRecord) -> Result<(), CoreError> {
        let redacted_args = redact_secrets(&entry.args_json);
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO permission_audit (
                id, session_id, agent_id, backend, tool_name, args_json,
                decision, rule_matched, decided_by, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                entry.id,
                entry.session_id,
                entry.agent_id,
                entry.backend,
                entry.tool_name,
                redacted_args,
                permission_decision_to_str(entry.decision),
                entry.rule_matched,
                entry.decided_by,
                entry.created_at,
            ],
        )?;
        Ok(())
    }

    /// Lists persisted permission audit records for `session_id` in chronological order.
    pub fn list_permission_audit(
        &self,
        session_id: &str,
    ) -> Result<Vec<PermissionAuditRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, agent_id, backend, tool_name, args_json,
                    decision, rule_matched, decided_by, created_at
             FROM permission_audit
             WHERE session_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;

        let rows = stmt.query_map(params![session_id], |row| {
            let id: String = row.get(0)?;
            let sid: String = row.get(1)?;
            let agent_id: Option<String> = row.get(2)?;
            let backend: String = row.get(3)?;
            let tool_name: String = row.get(4)?;
            let args_json: String = row.get(5)?;
            let decision_str: String = row.get(6)?;
            let rule_matched: String = row.get(7)?;
            let decided_by: String = row.get(8)?;
            let created_at: i64 = row.get(9)?;
            Ok((
                id,
                sid,
                agent_id,
                backend,
                tool_name,
                args_json,
                decision_str,
                rule_matched,
                decided_by,
                created_at,
            ))
        })?;

        let mut records = Vec::new();
        for row in rows {
            let (
                id,
                sid,
                agent_id,
                backend,
                tool_name,
                args_json,
                decision_str,
                rule_matched,
                decided_by,
                created_at,
            ) = row?;
            records.push(PermissionAuditRecord {
                id,
                session_id: sid,
                agent_id,
                backend,
                tool_name,
                args_json,
                decision: permission_decision_from_str(&decision_str)?,
                rule_matched,
                decided_by,
                created_at,
            });
        }
        Ok(records)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CoreError> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Internal("SQLite connection mutex poisoned".to_string()))
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn autonomy_mode_to_str(mode: AutonomyMode) -> &'static str {
    match mode {
        AutonomyMode::Plan => "plan",
        AutonomyMode::Supervised => "supervised",
        AutonomyMode::AutoWorkspace => "auto_workspace",
        AutonomyMode::Yolo => "yolo",
    }
}

fn autonomy_mode_from_str(s: &str) -> Result<AutonomyMode, CoreError> {
    match s {
        "plan" => Ok(AutonomyMode::Plan),
        "supervised" => Ok(AutonomyMode::Supervised),
        "auto_workspace" => Ok(AutonomyMode::AutoWorkspace),
        "yolo" => Ok(AutonomyMode::Yolo),
        other => Err(CoreError::InvalidData(format!(
            "unknown autonomy_mode in SQLite: '{other}'"
        ))),
    }
}

fn permission_decision_to_str(decision: PermissionDecision) -> &'static str {
    match decision {
        PermissionDecision::AllowOnce => "allow_once",
        PermissionDecision::AllowSession => "allow_session",
        PermissionDecision::Deny => "deny",
    }
}

fn permission_decision_from_str(s: &str) -> Result<PermissionDecision, CoreError> {
    match s {
        "allow_once" => Ok(PermissionDecision::AllowOnce),
        "allow_session" => Ok(PermissionDecision::AllowSession),
        "deny" => Ok(PermissionDecision::Deny),
        other => Err(CoreError::InvalidData(format!(
            "unknown permission decision in SQLite: '{other}'"
        ))),
    }
}

fn server_event_type(event: &ServerEvent) -> &'static str {
    match event {
        ServerEvent::SessionCreated { .. } => "session_created",
        ServerEvent::SessionUpdated { .. } => "session_updated",
        ServerEvent::SessionList { .. } => "session_list",
        ServerEvent::ReplayComplete { .. } => "replay_complete",
        ServerEvent::UserMessage { .. } => "user_message",
        ServerEvent::AgentStateChanged { .. } => "agent_state_changed",
        ServerEvent::ThinkingDelta { .. } => "thinking_delta",
        ServerEvent::TokenDelta { .. } => "token_delta",
        ServerEvent::ToolCallStarted { .. } => "tool_call_started",
        ServerEvent::ToolCallOutput { .. } => "tool_call_output",
        ServerEvent::ToolCallCompleted { .. } => "tool_call_completed",
        ServerEvent::PermissionRequested { .. } => "permission_requested",
        ServerEvent::PermissionResolved { .. } => "permission_resolved",
        ServerEvent::UsageUpdated { .. } => "usage_updated",
        ServerEvent::TurnCompleted => "turn_completed",
        ServerEvent::Error { .. } => "error",
        ServerEvent::CommandRejected { .. } => "command_rejected",
    }
}
