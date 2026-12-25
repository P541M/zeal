use crate::CoreError;
use crate::acl::restrict_path_to_owner;
use crate::permissions::redact_secrets;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckpointKind, CheckpointSummary, EventEnvelope,
    PermissionDecision, ServerEvent, SessionSummary, WorktreeStatus, WorktreeSummary,
};

/// Current SQLite schema version stored in `PRAGMA user_version`.
/// Databases written before Phase 2A report version 0; Phase 2A reports version 1;
/// Phase 3A reports version 2; Phase 2B-2 reports version 3.
const SCHEMA_VERSION: i64 = 3;

/// Persisted metadata for a Zeal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub workspace_id: String,
    pub workspace_root: String,
    pub title: String,
    pub autonomy_mode: AutonomyMode,
    pub active_backend: BackendKind,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub external_session_id: Option<String>,
    /// Set by a rewind: the next external CLI turn starts a fresh CLI session and
    /// must be given a summary of the surviving conversation.
    pub rewind_seed_pending: bool,
    pub created_at: i64,
}

impl SessionRecord {
    /// Converts this record into a wire [`SessionSummary`].
    #[must_use]
    pub fn to_summary(&self) -> SessionSummary {
        SessionSummary {
            session_id: self.id.clone(),
            title: self.title.clone(),
            workspace_root: self.workspace_root.clone(),
            autonomy_mode: self.autonomy_mode,
            active_backend: self.active_backend,
            model: self.model.clone(),
            acp_agent: self.acp_agent.clone(),
            created_at: self.created_at,
        }
    }
}

/// Persisted metadata for a managed Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRecord {
    pub id: String,
    pub session_id: String,
    pub path: String,
    pub branch: String,
    pub base_oid: String,
    pub status: WorktreeStatus,
    pub created_at: i64,
}

impl WorktreeRecord {
    /// Converts this record into a wire [`WorktreeSummary`].
    #[must_use]
    pub fn to_summary(&self, changed_files: u32) -> WorktreeSummary {
        WorktreeSummary {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            path: self.path.clone(),
            branch: self.branch.clone(),
            base_oid: self.base_oid.clone(),
            changed_files,
            status: self.status,
            created_at: self.created_at,
        }
    }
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

/// Values needed to record a checkpoint (§11.2).
#[derive(Debug, Clone, Copy)]
pub struct NewCheckpoint<'a> {
    pub session_id: &'a str,
    /// Sequence number of the user message that started the turn (0 for safety checkpoints).
    pub turn_seq: u64,
    pub kind: CheckpointKind,
    pub shadow_repo_path: &'a str,
    pub shadow_commit_oid: &'a str,
    pub tree_oid: &'a str,
    pub skipped_files: u32,
    pub skipped_paths: &'a [String],
    pub protected_globs: &'a [String],
    pub summary: &'a str,
}

/// Persisted checkpoint tied to a conversation position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub id: String,
    pub session_id: String,
    pub turn_seq: u64,
    /// Sequence number of this checkpoint's own `CheckpointCreated` event.
    pub event_seq: u64,
    pub kind: CheckpointKind,
    pub shadow_commit_oid: String,
    pub tree_oid: String,
    pub skipped_files: u32,
    pub skipped_paths: Vec<String>,
    pub protected_globs: Vec<String>,
    pub active_backend: Option<BackendKind>,
    pub external_session_id: Option<String>,
    pub rewind_seed_pending: bool,
    pub summary: String,
    pub created_at: i64,
}

impl CheckpointRecord {
    /// Converts this record into a wire [`CheckpointSummary`].
    #[must_use]
    pub fn to_summary(&self) -> CheckpointSummary {
        CheckpointSummary {
            checkpoint_id: self.id.clone(),
            kind: self.kind,
            summary: self.summary.clone(),
            created_at: self.created_at,
            skipped_files: self.skipped_files,
        }
    }
}

/// SQLite-backed append-only event store and session metadata repository.
pub struct EventStore {
    conn: Mutex<Connection>,
}

impl EventStore {
    /// Opens (or creates) the SQLite event store at `db_path`.
    ///
    /// Creates parent directories if missing, enables WAL mode and foreign key
    /// enforcement, restricts `db_path` to the current user, initializes the
    /// core schema, and applies lightweight additive migrations for Phase 0 DBs.
    pub fn open(db_path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| CoreError::Io {
                path: Some(parent.to_path_buf()),
                source,
            })?;
        }

        let mut conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        restrict_path_to_owner(db_path)?;

        // One IMMEDIATE transaction, so a daemon and a `--no-daemon` process opening
        // the same database at once cannot both migrate it.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found_version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if found_version > SCHEMA_VERSION {
            return Err(CoreError::InvalidData(format!(
                "database schema version {found_version} is newer than this build supports \
                 ({SCHEMA_VERSION}); update zeal"
            )));
        }
        tx.execute_batch(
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
                model TEXT,
                external_session_id TEXT,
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
            );

            CREATE TABLE IF NOT EXISTS checkpoints (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                turn_seq INTEGER NOT NULL,
                event_seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                shadow_commit_oid TEXT NOT NULL,
                tree_oid TEXT NOT NULL,
                skipped_files INTEGER NOT NULL DEFAULT 0,
                skipped_paths_json TEXT NOT NULL DEFAULT '[]',
                protected_globs_json TEXT NOT NULL DEFAULT '[]',
                active_backend TEXT,
                rewind_hid_seqs_json TEXT NOT NULL DEFAULT '[]',
                rewind_revealed_seqs_json TEXT NOT NULL DEFAULT '[]',
                external_session_id TEXT,
                rewind_seed_pending INTEGER NOT NULL DEFAULT 0,
                summary TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_checkpoints_session
                ON checkpoints(session_id, event_seq);

            CREATE TABLE IF NOT EXISTS worktrees (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                path TEXT NOT NULL,
                branch TEXT NOT NULL,
                base_oid TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_worktrees_session
                ON worktrees(session_id);

            CREATE TABLE IF NOT EXISTS memories (
                rowid INTEGER PRIMARY KEY,
                id TEXT NOT NULL UNIQUE,
                scope TEXT NOT NULL CHECK (scope IN ('global', 'workspace')),
                workspace_key TEXT,
                content TEXT NOT NULL,
                provenance TEXT NOT NULL,
                approved_at INTEGER,
                source_session_id TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                CHECK ((scope = 'global') = (workspace_key IS NULL))
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                content,
                content='memories',
                content_rowid='rowid',
                tokenize='unicode61'
            );
            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content)
                VALUES ('delete', old.rowid, old.content);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content)
                VALUES ('delete', old.rowid, old.content);
                INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
            END;

            CREATE TABLE IF NOT EXISTS usage_ledger (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                workspace_id TEXT NOT NULL REFERENCES workspaces(id),
                agent_backend TEXT NOT NULL,
                provider TEXT,
                model TEXT,
                input_tokens INTEGER,
                cached_tokens INTEGER,
                output_tokens INTEGER,
                cost_micros INTEGER,
                turn_count INTEGER NOT NULL,
                incomplete INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_usage_ledger_created
                ON usage_ledger(created_at);",
        )?;

        ensure_column(&tx, "sessions", "model", "TEXT")?;
        ensure_column(&tx, "sessions", "acp_agent", "TEXT")?;
        ensure_column(&tx, "sessions", "external_session_id", "TEXT")?;
        ensure_column(
            &tx,
            "sessions",
            "rewind_seed_pending",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&tx, "workspaces", "canonical_key", "TEXT")?;
        ensure_column(
            &tx,
            "checkpoints",
            "skipped_paths_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &tx,
            "checkpoints",
            "protected_globs_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(&tx, "checkpoints", "active_backend", "TEXT")?;
        ensure_column(
            &tx,
            "checkpoints",
            "rewind_hid_seqs_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &tx,
            "checkpoints",
            "rewind_revealed_seqs_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_workspaces_canonical_key
                ON workspaces(canonical_key);",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Creates a new session using default backend (`Echo`), model (`None`), and
    /// `Supervised` autonomy mode.
    pub fn create_session(
        &self,
        workspace_root: &str,
        title: Option<&str>,
    ) -> Result<SessionRecord, CoreError> {
        self.create_session_with_options(
            workspace_root,
            title,
            BackendKind::Echo,
            None,
            AutonomyMode::Supervised,
        )
    }

    /// Creates a new session with explicit backend, model, and autonomy mode.
    pub fn create_session_with_options(
        &self,
        workspace_root: &str,
        title: Option<&str>,
        active_backend: BackendKind,
        model: Option<&str>,
        autonomy_mode: AutonomyMode,
    ) -> Result<SessionRecord, CoreError> {
        self.create_session_with_acp_agent(
            workspace_root,
            title,
            active_backend,
            model,
            None,
            autonomy_mode,
        )
    }

    /// Creates a new session with explicit backend, model, optional ACP agent name,
    /// and autonomy mode.
    pub fn create_session_with_acp_agent(
        &self,
        workspace_root: &str,
        title: Option<&str>,
        active_backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
        autonomy_mode: AutonomyMode,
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

        let canonical_key = crate::trust::workspace_key(Path::new(workspace_root)).ok();
        let workspace_id = match existing_ws {
            Some(id) => {
                if let Some(ref key) = canonical_key {
                    tx.execute(
                        "UPDATE workspaces SET canonical_key = ?1
                         WHERE id = ?2 AND canonical_key IS NULL",
                        params![key, id],
                    )?;
                }
                id
            }
            None => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO workspaces (id, root_path, canonical_key, trusted, created_at)
                     VALUES (?1, ?2, ?3, 0, ?4)",
                    params![id, workspace_root, canonical_key, now],
                )?;
                id
            }
        };

        let session_id = Uuid::new_v4().to_string();
        let resolved_title = title.unwrap_or("Untitled session").to_string();

        tx.execute(
            "INSERT INTO sessions (
                id, workspace_id, title, autonomy_mode, active_backend, model, acp_agent, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                workspace_id,
                resolved_title,
                autonomy_mode_to_str(autonomy_mode),
                active_backend.as_str(),
                model,
                acp_agent,
                now
            ],
        )?;

        tx.commit()?;

        Ok(SessionRecord {
            id: session_id,
            workspace_id,
            workspace_root: workspace_root.to_string(),
            title: resolved_title,
            autonomy_mode,
            active_backend,
            model: model.map(str::to_string),
            acp_agent: acp_agent.map(str::to_string),
            external_session_id: None,
            rewind_seed_pending: false,
            created_at: now,
        })
    }

    /// Loads a single session record by `session_id`.
    pub fn get_session(&self, session_id: &str) -> Result<SessionRecord, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT s.id, s.workspace_id, w.root_path, s.title, s.autonomy_mode,
                        s.active_backend, s.model, s.acp_agent, s.external_session_id,
                        s.created_at, s.rewind_seed_pending
                 FROM sessions s
                 JOIN workspaces w ON w.id = s.workspace_id
                 WHERE s.id = ?1",
                params![session_id],
                read_session_row,
            )
            .optional()?;

        match row {
            Some(parsed) => session_record_from_row(parsed),
            None => Err(CoreError::SessionNotFound(session_id.to_string())),
        }
    }

    /// Appends `event` to `session_id` inside an `IMMEDIATE` transaction,
    /// assigning the next strictly monotonic per-session `seq`.
    pub fn append_event(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        event: &ServerEvent,
    ) -> Result<EventEnvelope, CoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let envelope = insert_event(&tx, session_id, agent_id, event)?;
        tx.commit()?;
        Ok(envelope)
    }

    /// Returns the live (not rewound) events for `session_id` with
    /// `seq > last_seen_seq` in ascending `seq` order.
    pub fn events_since(
        &self,
        session_id: &str,
        last_seen_seq: u64,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        self.query_events(session_id, last_seen_seq, false)
    }

    /// Returns every event of `session_id`, including events superseded by a rewind.
    pub fn events_including_superseded(
        &self,
        session_id: &str,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        self.query_events(session_id, 0, true)
    }

    fn query_events(
        &self,
        session_id: &str,
        last_seen_seq: u64,
        include_superseded: bool,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        let since_i64 = i64::try_from(last_seen_seq).unwrap_or(i64::MAX);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT session_id, seq, payload_json
             FROM events
             WHERE session_id = ?1 AND seq > ?2
               AND (?3 OR superseded_by_checkpoint_id IS NULL)
             ORDER BY seq ASC",
        )?;

        let rows = stmt.query_map(params![session_id, since_i64, include_superseded], |row| {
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
            "SELECT s.id, s.workspace_id, w.root_path, s.title, s.autonomy_mode,
                    s.active_backend, s.model, s.acp_agent, s.external_session_id,
                    s.created_at, s.rewind_seed_pending
             FROM sessions s
             JOIN workspaces w ON w.id = s.workspace_id
             ORDER BY s.created_at ASC, s.id ASC",
        )?;

        let rows = stmt.query_map([], read_session_row)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(session_record_from_row(row?)?);
        }

        Ok(sessions)
    }

    /// Lists wire [`SessionSummary`] records ordered by creation time.
    pub fn list_session_summaries(&self) -> Result<Vec<SessionSummary>, CoreError> {
        Ok(self
            .list_sessions()?
            .into_iter()
            .map(|r| r.to_summary())
            .collect())
    }

    /// Updates the persisted [`AutonomyMode`] for `session_id`.
    pub fn update_autonomy_mode(
        &self,
        session_id: &str,
        mode: AutonomyMode,
    ) -> Result<SessionRecord, CoreError> {
        {
            let conn = self.lock_conn()?;
            let updated = conn.execute(
                "UPDATE sessions SET autonomy_mode = ?1 WHERE id = ?2",
                params![autonomy_mode_to_str(mode), session_id],
            )?;
            if updated == 0 {
                return Err(CoreError::SessionNotFound(session_id.to_string()));
            }
        }
        self.get_session(session_id)
    }

    /// Updates the persisted backend and optional model for `session_id`.
    /// Clears `external_session_id` whenever the backend kind changes so a new
    /// backend never attempts to resume another backend's session ID.
    pub fn update_session_backend(
        &self,
        session_id: &str,
        backend: BackendKind,
        model: Option<&str>,
    ) -> Result<SessionRecord, CoreError> {
        self.update_session_backend_with_acp(session_id, backend, model, None)
    }

    /// Updates backend, model, and optional ACP agent name for `session_id`.
    /// Clears `external_session_id` if either `backend` or `acp_agent` changed.
    pub fn update_session_backend_with_acp(
        &self,
        session_id: &str,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Result<SessionRecord, CoreError> {
        let current = self.get_session(session_id)?;
        let reset_external =
            current.active_backend != backend || current.acp_agent.as_deref() != acp_agent;
        {
            let conn = self.lock_conn()?;
            if reset_external {
                conn.execute(
                    "UPDATE sessions
                     SET active_backend = ?1, model = ?2, acp_agent = ?3, external_session_id = NULL
                     WHERE id = ?4",
                    params![backend.as_str(), model, acp_agent, session_id],
                )?;
            } else {
                conn.execute(
                    "UPDATE sessions
                     SET active_backend = ?1, model = ?2, acp_agent = ?3
                     WHERE id = ?4",
                    params![backend.as_str(), model, acp_agent, session_id],
                )?;
            }
        }
        self.get_session(session_id)
    }

    /// Inserts a newly created managed Git worktree record.
    pub fn insert_worktree(&self, record: &WorktreeRecord) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO worktrees (id, session_id, path, branch, base_oid, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                record.id,
                record.session_id,
                record.path,
                record.branch,
                record.base_oid,
                worktree_status_to_str(record.status),
                record.created_at,
            ],
        )?;
        Ok(())
    }

    /// Looks up a managed Git worktree record by ID.
    pub fn get_worktree(&self, worktree_id: &str) -> Result<WorktreeRecord, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, session_id, path, branch, base_oid, status, created_at
                 FROM worktrees WHERE id = ?1",
                params![worktree_id],
                read_worktree_row,
            )
            .optional()?;
        match row {
            Some(r) => worktree_record_from_row(r),
            None => Err(CoreError::InvalidData(format!(
                "worktree not found: {worktree_id}"
            ))),
        }
    }

    /// Lists all worktree records belonging to `session_id`, newest first.
    pub fn list_worktrees(&self, session_id: &str) -> Result<Vec<WorktreeRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, path, branch, base_oid, status, created_at
             FROM worktrees
             WHERE session_id = ?1
             ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![session_id], read_worktree_row)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(worktree_record_from_row(row?)?);
        }
        Ok(results)
    }

    /// Updates the persisted lifecycle status of a managed worktree.
    pub fn update_worktree_status(
        &self,
        worktree_id: &str,
        status: WorktreeStatus,
    ) -> Result<WorktreeRecord, CoreError> {
        {
            let conn = self.lock_conn()?;
            let updated = conn.execute(
                "UPDATE worktrees SET status = ?1 WHERE id = ?2",
                params![worktree_status_to_str(status), worktree_id],
            )?;
            if updated == 0 {
                return Err(CoreError::InvalidData(format!(
                    "worktree not found: {worktree_id}"
                )));
            }
        }
        self.get_worktree(worktree_id)
    }

    /// Persists the backend-native external session ID for future turn resumption.
    pub fn update_external_session_id(
        &self,
        session_id: &str,
        external_session_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE sessions
             SET external_session_id = ?1,
                 rewind_seed_pending = CASE WHEN ?1 IS NULL THEN rewind_seed_pending ELSE 0 END
             WHERE id = ?2",
            params![external_session_id, session_id],
        )?;
        if updated == 0 {
            return Err(CoreError::SessionNotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// Records a checkpoint and its `CheckpointCreated` event in one transaction.
    pub fn insert_checkpoint(
        &self,
        new: &NewCheckpoint<'_>,
    ) -> Result<(CheckpointRecord, EventEnvelope), CoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session: Option<(String, Option<String>, Option<String>, bool)> = tx
            .query_row(
                "SELECT workspace_id, active_backend, external_session_id, rewind_seed_pending
                 FROM sessions WHERE id = ?1",
                params![new.session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((workspace_id, active_backend_str, external_session_id, rewind_seed_pending)) =
            session
        else {
            return Err(CoreError::SessionNotFound(new.session_id.to_string()));
        };
        let active_backend = match active_backend_str.as_deref() {
            Some(s) => Some(backend_kind_from_str(s)?),
            None => Some(BackendKind::Echo),
        };

        let mut record = CheckpointRecord {
            id: Uuid::new_v4().to_string(),
            session_id: new.session_id.to_string(),
            turn_seq: new.turn_seq,
            event_seq: 0,
            kind: new.kind,
            shadow_commit_oid: new.shadow_commit_oid.to_string(),
            tree_oid: new.tree_oid.to_string(),
            skipped_files: new.skipped_files,
            skipped_paths: new.skipped_paths.to_vec(),
            protected_globs: new.protected_globs.to_vec(),
            active_backend,
            external_session_id,
            rewind_seed_pending,
            summary: redact_secrets(new.summary),
            created_at: now_unix_secs(),
        };
        let envelope = insert_event(
            &tx,
            new.session_id,
            None,
            &ServerEvent::CheckpointCreated {
                checkpoint: record.to_summary(),
            },
        )?;
        record.event_seq = envelope.seq;

        let skipped_paths_json = serde_json::to_string(&record.skipped_paths)?;
        let protected_globs_json = serde_json::to_string(&record.protected_globs)?;
        tx.execute(
            "INSERT INTO checkpoints (
                id, session_id, turn_seq, event_seq, kind, shadow_commit_oid, tree_oid,
                skipped_files, skipped_paths_json, protected_globs_json, active_backend,
                external_session_id, rewind_seed_pending, summary, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                record.id,
                record.session_id,
                seq_to_i64(record.turn_seq)?,
                seq_to_i64(record.event_seq)?,
                checkpoint_kind_to_str(record.kind),
                record.shadow_commit_oid,
                record.tree_oid,
                record.skipped_files,
                skipped_paths_json,
                protected_globs_json,
                record.active_backend.map(BackendKind::as_str),
                record.external_session_id,
                record.rewind_seed_pending,
                record.summary,
                record.created_at,
            ],
        )?;
        tx.execute(
            "UPDATE workspaces SET shadow_repo_path = ?1 WHERE id = ?2",
            params![new.shadow_repo_path, workspace_id],
        )?;
        tx.commit()?;
        Ok((record, envelope))
    }

    /// Lists the checkpoints a user can still rewind to, newest first.
    ///
    /// A checkpoint disappears from the list while the event that recorded it is
    /// superseded, and comes back if that rewind is undone.
    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.session_id, c.turn_seq, c.event_seq, c.kind, c.shadow_commit_oid,
                    c.tree_oid, c.skipped_files, c.skipped_paths_json, c.protected_globs_json,
                    c.active_backend, c.external_session_id, c.rewind_seed_pending, c.summary,
                    c.created_at
             FROM checkpoints c
             JOIN events e ON e.session_id = c.session_id AND e.seq = c.event_seq
             WHERE c.session_id = ?1 AND e.superseded_by_checkpoint_id IS NULL
             ORDER BY c.event_seq DESC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                CheckpointRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    turn_seq: 0,
                    event_seq: 0,
                    kind: CheckpointKind::Turn,
                    shadow_commit_oid: row.get(5)?,
                    tree_oid: row.get(6)?,
                    skipped_files: row.get(7)?,
                    skipped_paths: Vec::new(),
                    protected_globs: Vec::new(),
                    active_backend: None,
                    external_session_id: row.get(11)?,
                    rewind_seed_pending: row.get(12)?,
                    summary: row.get(13)?,
                    created_at: row.get(14)?,
                },
            ))
        })?;

        let mut records = Vec::new();
        for row in rows {
            let (turn_seq, event_seq, kind, skipped_json, globs_json, backend_str, mut record) =
                row?;
            record.turn_seq = seq_from_i64(turn_seq)?;
            record.event_seq = seq_from_i64(event_seq)?;
            record.kind = checkpoint_kind_from_str(&kind)?;
            record.skipped_paths = serde_json::from_str(&skipped_json)?;
            record.protected_globs = serde_json::from_str(&globs_json)?;
            record.active_backend = match backend_str.as_deref() {
                Some(s) => Some(backend_kind_from_str(s)?),
                None => None,
            };
            records.push(record);
        }
        Ok(records)
    }

    /// Returns the `protected_globs` from the latest checkpoint of `workspace_root`
    /// across all sessions (including superseded checkpoints), matched by canonical
    /// workspace key.
    pub fn latest_workspace_protected_globs(
        &self,
        workspace_root: &str,
    ) -> Result<Vec<String>, CoreError> {
        let conn = self.lock_conn()?;
        let canonical = crate::trust::workspace_key(Path::new(workspace_root)).ok();
        let row: Option<String> = match canonical.as_deref() {
            Some(key) => conn
                .query_row(
                    "SELECT c.protected_globs_json
                     FROM checkpoints c
                     JOIN sessions s ON s.id = c.session_id
                     JOIN workspaces w ON w.id = s.workspace_id
                     WHERE w.canonical_key = ?1 OR w.root_path = ?2
                     ORDER BY c.created_at DESC, c.rowid DESC
                     LIMIT 1",
                    params![key, workspace_root],
                    |row| row.get(0),
                )
                .optional()?,
            None => conn
                .query_row(
                    "SELECT c.protected_globs_json
                     FROM checkpoints c
                     JOIN sessions s ON s.id = c.session_id
                     JOIN workspaces w ON w.id = s.workspace_id
                     WHERE w.root_path = ?1
                     ORDER BY c.created_at DESC, c.rowid DESC
                     LIMIT 1",
                    params![workspace_root],
                    |row| row.get(0),
                )
                .optional()?,
        };
        match row {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Vec::new()),
        }
    }

    /// Moves the conversation of `target.session_id` back to `target` after the
    /// files were restored, and appends `restored_event`.
    ///
    /// Superseded events are kept and tagged with `safety.id`. Rewinding to a
    /// safety checkpoint therefore also revives everything that rewind superseded.
    /// Mode and backend changes stay live, because rewinding does not revert them.
    pub fn rewind_session(
        &self,
        target: &CheckpointRecord,
        safety: &CheckpointRecord,
        restored_event: &ServerEvent,
    ) -> Result<EventEnvelope, CoreError> {
        // Messages queued during an earlier turn have a lower seq than their own
        // turn's checkpoint, so user messages are cut by turn, not by checkpoint seq.
        let first_user_seq = match target.kind {
            CheckpointKind::Turn => target.turn_seq,
            CheckpointKind::PreShell => target.turn_seq.saturating_add(1),
            CheckpointKind::Safety => target.event_seq,
        };

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Collect all currently-live events that this rewind hides.
        let mut hid_seqs: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT seq FROM events
                 WHERE session_id = ?1
                   AND superseded_by_checkpoint_id IS NULL
                   AND seq < ?2
                   AND event_type <> 'session_updated'
                   AND (seq >= ?3 OR (event_type = 'user_message' AND seq >= ?4))
                 ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(
                params![
                    target.session_id,
                    seq_to_i64(safety.event_seq)?,
                    seq_to_i64(target.event_seq)?,
                    seq_to_i64(first_user_seq)?,
                ],
                |row| row.get::<_, i64>(0),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut revealed_seqs: Vec<i64> = Vec::new();
        if target.kind == CheckpointKind::Safety {
            // Reversing a previous rewind hides what it revealed and reveals what it hid.
            let (prev_hid_json, prev_rev_json): (String, String) = tx.query_row(
                "SELECT rewind_hid_seqs_json, rewind_revealed_seqs_json
                 FROM checkpoints WHERE id = ?1",
                params![target.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let prev_hid: Vec<i64> = serde_json::from_str(&prev_hid_json)?;
            let prev_rev: Vec<i64> = serde_json::from_str(&prev_rev_json)?;

            for seq in prev_rev {
                if !hid_seqs.contains(&seq) {
                    let is_live: Option<i64> = tx
                        .query_row(
                            "SELECT 1 FROM events
                             WHERE session_id = ?1 AND seq = ?2
                               AND superseded_by_checkpoint_id IS NULL",
                            params![target.session_id, seq],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if is_live.is_some() {
                        hid_seqs.push(seq);
                    }
                }
            }
            for seq in prev_hid {
                let is_superseded: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM events
                         WHERE session_id = ?1 AND seq = ?2
                           AND superseded_by_checkpoint_id IS NOT NULL",
                        params![target.session_id, seq],
                        |row| row.get(0),
                    )
                    .optional()?;
                if is_superseded.is_some() {
                    revealed_seqs.push(seq);
                }
            }
        }

        // Side chat goes on while the files are restored. A question asked since the safety
        // checkpoint has seen the conversation that this rewind hides, and an answer or a
        // promotion stays only with its question.
        let late_side_chat: Vec<(i64, String, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "SELECT seq, event_type, json_extract(payload_json, '$.question_seq')
                 FROM events
                 WHERE session_id = ?1
                   AND superseded_by_checkpoint_id IS NULL
                   AND seq >= ?2
                   AND event_type IN
                       ('side_chat_question', 'side_chat_answer', 'side_chat_promoted')
                 ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(
                params![target.session_id, seq_to_i64(safety.event_seq)?],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (seq, event_type, question_seq) in late_side_chat {
            if event_type == "side_chat_question"
                || question_seq.is_some_and(|question| hid_seqs.contains(&question))
            {
                hid_seqs.push(seq);
            }
        }

        hid_seqs.sort_unstable();
        hid_seqs.dedup();
        revealed_seqs.sort_unstable();
        revealed_seqs.dedup();

        for &seq in &hid_seqs {
            tx.execute(
                "UPDATE events SET superseded_by_checkpoint_id = ?1
                 WHERE session_id = ?2 AND seq = ?3",
                params![safety.id, target.session_id, seq],
            )?;
        }
        for &seq in &revealed_seqs {
            tx.execute(
                "UPDATE events SET superseded_by_checkpoint_id = NULL
                 WHERE session_id = ?1 AND seq = ?2",
                params![target.session_id, seq],
            )?;
        }

        let hid_json = serde_json::to_string(&hid_seqs)?;
        let rev_json = serde_json::to_string(&revealed_seqs)?;
        tx.execute(
            "UPDATE checkpoints
             SET rewind_hid_seqs_json = ?1, rewind_revealed_seqs_json = ?2
             WHERE id = ?3",
            params![hid_json, rev_json, safety.id],
        )?;

        let current_backend_str: Option<String> = tx.query_row(
            "SELECT active_backend FROM sessions WHERE id = ?1",
            params![target.session_id],
            |row| row.get(0),
        )?;
        let current_backend = match current_backend_str.as_deref() {
            Some(s) => backend_kind_from_str(s)?,
            None => BackendKind::Echo,
        };

        let (external_session_id, seed_pending) = if target.kind == CheckpointKind::Safety
            && target.active_backend == Some(current_backend)
        {
            (
                target.external_session_id.as_deref(),
                target.rewind_seed_pending,
            )
        } else {
            (None, true)
        };
        tx.execute(
            "UPDATE sessions SET external_session_id = ?1, rewind_seed_pending = ?2 WHERE id = ?3",
            params![external_session_id, seed_pending, target.session_id],
        )?;
        let envelope = insert_event(&tx, &target.session_id, None, restored_event)?;
        tx.commit()?;
        Ok(envelope)
    }

    /// Returns the configuration hash trusted for the canonical workspace `key`.
    pub fn trusted_bundle(&self, key: &str) -> Result<Option<String>, CoreError> {
        self.with_conn(|conn| {
            let sha = conn
                .query_row(
                    "SELECT trusted_config_sha256 FROM workspaces
                     WHERE canonical_key = ?1 AND trusted = 1
                     ORDER BY trusted_at DESC LIMIT 1",
                    params![key],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?;
            Ok(sha.flatten())
        })
    }

    /// Pins (`Some`) or clears (`None`) the trusted configuration hash of every
    /// row that resolves to `key`, creating a row for `root_path` if none exists.
    pub fn set_workspace_trust(
        &self,
        key: &str,
        root_path: &str,
        bundle_sha256: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = now_unix_secs();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO workspaces (id, root_path, canonical_key, trusted, created_at)
             VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(root_path) DO UPDATE SET canonical_key = excluded.canonical_key",
            params![Uuid::new_v4().to_string(), root_path, key, now],
        )?;
        tx.execute(
            "UPDATE workspaces
             SET trusted = ?1, trusted_config_sha256 = ?2, trusted_at = ?3
             WHERE canonical_key = ?4",
            params![
                bundle_sha256.is_some(),
                bundle_sha256,
                bundle_sha256.map(|_| now),
                key
            ],
        )?;
        tx.commit()?;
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

    pub(crate) fn with_conn<T>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut conn = self.lock_conn()?;
        op(&mut conn)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CoreError> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Internal("SQLite connection mutex poisoned".to_string()))
    }
}

/// Appends one event inside an open transaction and returns its envelope.
fn insert_event(
    tx: &Transaction<'_>,
    session_id: &str,
    agent_id: Option<&str>,
    event: &ServerEvent,
) -> Result<EventEnvelope, CoreError> {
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

    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO events (session_id, seq, agent_id, event_type, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            session_id,
            next_seq,
            agent_id,
            server_event_type(event),
            serde_json::to_string(event)?,
            now_unix_secs()
        ],
    )?;

    Ok(EventEnvelope {
        session_id: session_id.to_string(),
        seq: seq_from_i64(next_seq)?,
        event: event.clone(),
    })
}

fn seq_from_i64(value: i64) -> Result<u64, CoreError> {
    u64::try_from(value)
        .map_err(|_| CoreError::InvalidData(format!("invalid negative event sequence: {value}")))
}

fn seq_to_i64(value: u64) -> Result<i64, CoreError> {
    i64::try_from(value)
        .map_err(|_| CoreError::InvalidData(format!("event sequence out of range: {value}")))
}

type RawSessionRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    bool,
);

fn read_session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawSessionRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
    ))
}

fn session_record_from_row(row: RawSessionRow) -> Result<SessionRecord, CoreError> {
    let (
        id,
        workspace_id,
        workspace_root,
        title,
        mode_str,
        backend_str,
        model,
        acp_agent,
        external_session_id,
        created_at,
        rewind_seed_pending,
    ) = row;
    let autonomy_mode = autonomy_mode_from_str(&mode_str)?;
    let active_backend = match backend_str.as_deref() {
        Some(s) => backend_kind_from_str(s)?,
        None => BackendKind::Echo,
    };
    Ok(SessionRecord {
        id,
        workspace_id,
        workspace_root,
        title,
        autonomy_mode,
        active_backend,
        model,
        acp_agent,
        external_session_id,
        rewind_seed_pending,
        created_at,
    })
}

type RawWorktreeRow = (String, String, String, String, String, String, i64);

fn read_worktree_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawWorktreeRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn worktree_record_from_row(row: RawWorktreeRow) -> Result<WorktreeRecord, CoreError> {
    let (id, session_id, path, branch, base_oid, status_str, created_at) = row;
    let status = worktree_status_from_str(&status_str)?;
    Ok(WorktreeRecord {
        id,
        session_id,
        path,
        branch,
        base_oid,
        status,
        created_at,
    })
}

fn worktree_status_to_str(status: WorktreeStatus) -> &'static str {
    match status {
        WorktreeStatus::Active => "active",
        WorktreeStatus::Merged => "merged",
        WorktreeStatus::Discarded => "discarded",
    }
}

fn worktree_status_from_str(s: &str) -> Result<WorktreeStatus, CoreError> {
    match s {
        "active" => Ok(WorktreeStatus::Active),
        "merged" => Ok(WorktreeStatus::Merged),
        "discarded" => Ok(WorktreeStatus::Discarded),
        other => Err(CoreError::InvalidData(format!(
            "unknown worktree status in SQLite: '{other}'"
        ))),
    }
}

fn ensure_column(
    conn: &Connection,
    table: &str,
    column_name: &str,
    sql_type: &str,
) -> Result<(), CoreError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut has_col = false;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for row in rows {
        if row? == column_name {
            has_col = true;
            break;
        }
    }
    if !has_col {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column_name} {sql_type};"
        ))?;
    }
    Ok(())
}

pub(crate) fn now_unix_secs() -> i64 {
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

fn backend_kind_from_str(s: &str) -> Result<BackendKind, CoreError> {
    match s {
        "native" => Ok(BackendKind::Native),
        "claude" => Ok(BackendKind::Claude),
        "codex" => Ok(BackendKind::Codex),
        "acp" => Ok(BackendKind::Acp),
        "echo" => Ok(BackendKind::Echo),
        other => Err(CoreError::InvalidData(format!(
            "unknown active_backend in SQLite: '{other}'"
        ))),
    }
}

fn checkpoint_kind_to_str(kind: CheckpointKind) -> &'static str {
    match kind {
        CheckpointKind::Turn => "turn",
        CheckpointKind::PreShell => "pre_shell",
        CheckpointKind::Safety => "safety",
    }
}

fn checkpoint_kind_from_str(s: &str) -> Result<CheckpointKind, CoreError> {
    match s {
        "turn" => Ok(CheckpointKind::Turn),
        "pre_shell" => Ok(CheckpointKind::PreShell),
        "safety" => Ok(CheckpointKind::Safety),
        other => Err(CoreError::InvalidData(format!(
            "unknown checkpoint kind in SQLite: '{other}'"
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
        ServerEvent::RateLimitHit { .. } => "rate_limit_hit",
        ServerEvent::TurnCompleted => "turn_completed",
        ServerEvent::Error { .. } => "error",
        ServerEvent::CommandRejected { .. } => "command_rejected",
        ServerEvent::WorkspaceTrustStatus { .. } => "workspace_trust_status",
        ServerEvent::CheckpointCreated { .. } => "checkpoint_created",
        ServerEvent::CheckpointFailed { .. } => "checkpoint_failed",
        ServerEvent::CheckpointList { .. } => "checkpoint_list",
        ServerEvent::CheckpointRestored { .. } => "checkpoint_restored",
        ServerEvent::HookCompleted { .. } => "hook_completed",
        ServerEvent::VerificationFailed { .. } => "verification_failed",
        ServerEvent::WorktreeStatusChanged { .. } => "worktree_status_changed",
        ServerEvent::WorktreeList { .. } => "worktree_list",
        ServerEvent::DiffUpdated { .. } => "diff_updated",
        ServerEvent::WorktreeMerged { .. } => "worktree_merged",
        ServerEvent::ContextCompacted { .. } => "context_compacted",
        ServerEvent::ContextCompactionFailed { .. } => "context_compaction_failed",
        ServerEvent::ContextTainted { .. } => "context_tainted",
        ServerEvent::PinnedContext { .. } => "pinned_context",
        ServerEvent::MemoryList { .. } => "memory_list",
        ServerEvent::MemoryChanged { .. } => "memory_changed",
        ServerEvent::UsageReport { .. } => "usage_report",
        ServerEvent::ContextAttached { .. } => "context_attached",
        ServerEvent::ExtensionNotice { .. } => "extension_notice",
        ServerEvent::SideChatQuestion { .. } => "side_chat_question",
        ServerEvent::SideChatAnswer { .. } => "side_chat_answer",
        ServerEvent::SideChatPromoted { .. } => "side_chat_promoted",
        ServerEvent::ExtensionList { .. } => "extension_list",
    }
}
