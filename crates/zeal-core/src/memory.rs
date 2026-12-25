//! Scoped user and agent memory store with full-text search.

use crate::CoreError;
use crate::permissions::redact_secrets;
use crate::store::{EventStore, now_unix_secs};
use crate::trust::workspace_key;
use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::collections::HashSet;
use std::path::Path;
use uuid::Uuid;
use zeal_protocol::{MemoryEntry, MemoryProvenance, MemoryScope};

/// Maximum normalized length (in Unicode scalar values) of a stored memory.
pub const MAX_MEMORY_CHARS: usize = 300;

/// Maximum number of memories allowed per scope (global or a single workspace).
pub const MAX_MEMORIES_PER_SCOPE: usize = 500;

/// Maximum number of search terms extracted from user or prompt text for FTS5.
const MAX_FTS_TERMS: usize = 16;

/// Minimum length of an ID prefix accepted by approve/delete operations.
const MIN_ID_PREFIX_CHARS: usize = 4;

/// Maximum number of redaction passes in [`normalize_memory`] before refusing unstable text.
const MAX_REDACT_ROUNDS: usize = 8;

/// One line without control characters, redacted. This exact text is shown for approval and stored.
/// Error if it is empty or longer than `MAX_MEMORY_CHARS` afterwards.
pub fn normalize_memory(raw: &str) -> Result<String, CoreError> {
    let mut single_line = String::with_capacity(raw.len());
    let mut pending_space = false;

    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !single_line.is_empty() {
                pending_space = true;
            }
        } else if ch.is_control() || is_invisible(ch) {
            // The user approves what is on the screen, so nothing unseen may be stored.
        } else {
            if pending_space {
                single_line.push(' ');
                pending_space = false;
            }
            single_line.push(ch);
        }
    }

    // Last, so that a removed character cannot hide the rest of a key.
    // Repeat redaction until it reaches a fixed point so later redaction passes
    // (such as on the permission card) cannot alter the text the user approved.
    let mut cleaned = single_line;
    let mut settled = false;
    for _ in 0..MAX_REDACT_ROUNDS {
        let next = redact_secrets(&cleaned);
        if next == cleaned {
            settled = true;
            break;
        }
        cleaned = next;
    }
    if !settled {
        return Err(CoreError::InvalidData(
            "memory content did not stabilize after secret redaction".to_string(),
        ));
    }
    if cleaned.is_empty() {
        return Err(CoreError::InvalidData(
            "memory content cannot be empty".to_string(),
        ));
    }
    if cleaned.chars().count() > MAX_MEMORY_CHARS {
        return Err(CoreError::InvalidData(format!(
            "memory content exceeds {MAX_MEMORY_CHARS} characters"
        )));
    }
    Ok(cleaned)
}

/// Format characters that have no glyph or change the order of the text around them.
const fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Parameters for storing or updating a memory entry.
#[derive(Debug, Clone, Copy)]
pub struct NewMemory<'a> {
    pub scope: MemoryScope,
    pub workspace_root: &'a str,
    pub content: &'a str,
    pub provenance: MemoryProvenance,
    pub approved_by_user: bool,
    pub source_session_id: Option<&'a str>,
}

impl EventStore {
    /// Stores a new memory entry, or updates an existing entry with identical normalized
    /// text in the same scope and workspace.
    ///
    /// Refuses `Global` saves unless `approved_by_user` is `true`.
    pub fn save_memory(&self, new: &NewMemory<'_>) -> Result<MemoryEntry, CoreError> {
        if new.scope == MemoryScope::Global && !new.approved_by_user {
            return Err(CoreError::InvalidData(
                "global memories require explicit user approval".to_string(),
            ));
        }

        let content = normalize_memory(new.content)?;
        let ws_key = match new.scope {
            MemoryScope::Global => None,
            MemoryScope::Workspace => Some(workspace_key(Path::new(new.workspace_root))?),
        };

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_unix_secs();
            let incoming_approved =
                new.approved_by_user || new.provenance == MemoryProvenance::User;

            let existing = find_exact_memory(&tx, new.scope, ws_key.as_deref(), &content)?;
            let entry = if let Some(row) = existing {
                let merged_prov = stronger_provenance(row.provenance, new.provenance);
                let merged_approved_at = match row.approved_at {
                    Some(ts) => Some(ts),
                    None if incoming_approved => Some(now),
                    None => None,
                };
                let merged_session = if provenance_rank(new.provenance)
                    >= provenance_rank(row.provenance)
                    && new.source_session_id.is_some()
                {
                    new.source_session_id.map(str::to_string)
                } else {
                    row.source_session_id
                };

                tx.execute(
                    "UPDATE memories
                     SET provenance = ?1, approved_at = ?2, source_session_id = ?3, updated_at = ?4
                     WHERE id = ?5",
                    params![
                        provenance_to_str(merged_prov),
                        merged_approved_at,
                        merged_session,
                        now,
                        row.id
                    ],
                )?;

                MemoryEntry {
                    id: row.id,
                    scope: row.scope,
                    content: row.content,
                    provenance: merged_prov,
                    approved: is_approved(merged_prov, merged_approved_at),
                    source_session_id: merged_session,
                    updated_at: now,
                }
            } else {
                let count = count_memories_in_scope(&tx, new.scope, ws_key.as_deref())?;
                if count >= MAX_MEMORIES_PER_SCOPE {
                    return Err(CoreError::InvalidData(format!(
                        "memory limit ({MAX_MEMORIES_PER_SCOPE}) reached for this scope"
                    )));
                }

                let id = Uuid::new_v4().to_string();
                let approved_at = if incoming_approved { Some(now) } else { None };
                let source_session_id = new.source_session_id.map(str::to_string);

                tx.execute(
                    "INSERT INTO memories
                        (id, scope, workspace_key, content, provenance, approved_at,
                         source_session_id, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        scope_to_str(new.scope),
                        ws_key,
                        content,
                        provenance_to_str(new.provenance),
                        approved_at,
                        source_session_id,
                        now,
                        now
                    ],
                )?;

                MemoryEntry {
                    id,
                    scope: new.scope,
                    content,
                    provenance: new.provenance,
                    approved: is_approved(new.provenance, approved_at),
                    source_session_id,
                    updated_at: now,
                }
            };

            tx.commit()?;
            Ok(entry)
        })
    }

    /// Global entries and those of the workspace. With a query: best match first. Without: newest first.
    pub fn find_memories(
        &self,
        workspace_root: &str,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, CoreError> {
        let ws_key = workspace_key(Path::new(workspace_root))?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let fts_query = query.and_then(build_fts_query);

        self.with_conn(|conn| {
            let mut entries = Vec::new();
            if let Some(fts) = fts_query {
                let mut stmt = conn.prepare(
                    "SELECT m.id, m.scope, m.content, m.provenance, m.approved_at,
                            m.source_session_id, m.updated_at
                     FROM memories_fts f
                     JOIN memories m ON m.rowid = f.rowid
                     WHERE memories_fts MATCH ?1
                       AND (m.scope = 'global' OR (m.scope = 'workspace' AND m.workspace_key = ?2))
                     ORDER BY bm25(memories_fts) ASC, m.updated_at DESC, m.rowid DESC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![fts, ws_key, limit_i64], read_memory_row)?;
                for row in rows {
                    entries.push(row_to_entry(row?)?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, scope, content, provenance, approved_at,
                            source_session_id, updated_at
                     FROM memories
                     WHERE scope = 'global' OR (scope = 'workspace' AND workspace_key = ?1)
                     ORDER BY updated_at DESC, rowid DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![ws_key, limit_i64], read_memory_row)?;
                for row in rows {
                    entries.push(row_to_entry(row?)?);
                }
            }
            Ok(entries)
        })
    }

    /// Entries for the start of a turn: matches for `prompt`, then recent ones, never unapproved tainted ones.
    pub fn memories_for_prompt(
        &self,
        workspace_root: &str,
        prompt: &str,
        max_chars: usize,
    ) -> Result<Vec<MemoryEntry>, CoreError> {
        let ws_key = workspace_key(Path::new(workspace_root))?;
        if max_chars == 0 {
            return Ok(Vec::new());
        }
        let fts_query = build_fts_query(prompt);
        let row_cap = i64::try_from(max_chars.min(MAX_MEMORIES_PER_SCOPE * 2)).unwrap_or(1000);

        self.with_conn(|conn| {
            let mut selected = Vec::new();
            let mut seen = HashSet::new();
            let mut used_chars = 0usize;

            if let Some(fts) = fts_query {
                let mut stmt = conn.prepare(
                    "SELECT m.id, m.scope, m.content, m.provenance, m.approved_at,
                            m.source_session_id, m.updated_at
                     FROM memories_fts f
                     JOIN memories m ON m.rowid = f.rowid
                     WHERE memories_fts MATCH ?1
                       AND (m.scope = 'global' OR (m.scope = 'workspace' AND m.workspace_key = ?2))
                       AND (m.provenance != 'external_tainted' OR m.approved_at IS NOT NULL)
                     ORDER BY bm25(memories_fts) ASC, m.updated_at DESC, m.rowid DESC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![fts, ws_key, row_cap], read_memory_row)?;
                for row in rows {
                    let entry = row_to_entry(row?)?;
                    let len = entry.content.chars().count();
                    if used_chars + len <= max_chars && seen.insert(entry.id.clone()) {
                        used_chars += len;
                        selected.push(entry);
                        if used_chars == max_chars {
                            return Ok(selected);
                        }
                    }
                }
            }

            let mut stmt = conn.prepare(
                "SELECT id, scope, content, provenance, approved_at,
                        source_session_id, updated_at
                 FROM memories
                 WHERE (scope = 'global' OR (scope = 'workspace' AND workspace_key = ?1))
                   AND (provenance != 'external_tainted' OR approved_at IS NOT NULL)
                 ORDER BY updated_at DESC, rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![ws_key, row_cap], read_memory_row)?;
            for row in rows {
                let entry = row_to_entry(row?)?;
                if seen.contains(&entry.id) {
                    continue;
                }
                let len = entry.content.chars().count();
                if used_chars + len <= max_chars {
                    used_chars += len;
                    seen.insert(entry.id.clone());
                    selected.push(entry);
                    if used_chars == max_chars {
                        break;
                    }
                }
            }

            Ok(selected)
        })
    }

    /// Approves the single memory visible from `workspace_root` whose ID starts with `id_prefix`.
    pub fn approve_memory(
        &self,
        workspace_root: &str,
        id_prefix: &str,
    ) -> Result<MemoryEntry, CoreError> {
        let ws_key = workspace_key(Path::new(workspace_root))?;
        let prefix = validate_id_prefix(id_prefix)?;

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = resolve_visible_memory(&tx, &ws_key, prefix)?;
            let now = now_unix_secs();

            let (approved_at, updated_at) = if let Some(existing_ts) = row.approved_at {
                (Some(existing_ts), row.updated_at)
            } else {
                tx.execute(
                    "UPDATE memories SET approved_at = ?1, updated_at = ?1 WHERE id = ?2",
                    params![now, row.id],
                )?;
                (Some(now), now)
            };

            tx.commit()?;
            Ok(MemoryEntry {
                id: row.id,
                scope: row.scope,
                content: row.content,
                provenance: row.provenance,
                approved: is_approved(row.provenance, approved_at),
                source_session_id: row.source_session_id,
                updated_at,
            })
        })
    }

    /// Deletes the single memory visible from `workspace_root` whose ID starts with `id_prefix`.
    pub fn delete_memory(
        &self,
        workspace_root: &str,
        id_prefix: &str,
    ) -> Result<MemoryEntry, CoreError> {
        let ws_key = workspace_key(Path::new(workspace_root))?;
        let prefix = validate_id_prefix(id_prefix)?;

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = resolve_visible_memory(&tx, &ws_key, prefix)?;

            tx.execute("DELETE FROM memories WHERE id = ?1", params![row.id])?;
            tx.commit()?;

            Ok(MemoryEntry {
                id: row.id,
                scope: row.scope,
                content: row.content,
                provenance: row.provenance,
                approved: is_approved(row.provenance, row.approved_at),
                source_session_id: row.source_session_id,
                updated_at: row.updated_at,
            })
        })
    }
}

struct StoredMemoryRow {
    id: String,
    scope: MemoryScope,
    content: String,
    provenance: MemoryProvenance,
    approved_at: Option<i64>,
    source_session_id: Option<String>,
    updated_at: i64,
}

type RawMemoryRow = (
    String,
    String,
    String,
    String,
    Option<i64>,
    Option<String>,
    i64,
);

fn read_memory_row(row: &Row<'_>) -> rusqlite::Result<RawMemoryRow> {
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

fn parse_stored_row(raw: RawMemoryRow) -> Result<StoredMemoryRow, CoreError> {
    let (id, scope_str, content, prov_str, approved_at, source_session_id, updated_at) = raw;
    Ok(StoredMemoryRow {
        id,
        scope: scope_from_str(&scope_str)?,
        content,
        provenance: provenance_from_str(&prov_str)?,
        approved_at,
        source_session_id,
        updated_at,
    })
}

fn row_to_entry(raw: RawMemoryRow) -> Result<MemoryEntry, CoreError> {
    let row = parse_stored_row(raw)?;
    Ok(MemoryEntry {
        id: row.id,
        scope: row.scope,
        content: row.content,
        provenance: row.provenance,
        approved: is_approved(row.provenance, row.approved_at),
        source_session_id: row.source_session_id,
        updated_at: row.updated_at,
    })
}

fn find_exact_memory(
    tx: &Transaction<'_>,
    scope: MemoryScope,
    ws_key: Option<&str>,
    content: &str,
) -> Result<Option<StoredMemoryRow>, CoreError> {
    let raw = match scope {
        MemoryScope::Global => tx
            .query_row(
                "SELECT id, scope, content, provenance, approved_at, source_session_id, updated_at
                 FROM memories
                 WHERE scope = 'global' AND workspace_key IS NULL AND content = ?1",
                params![content],
                read_memory_row,
            )
            .optional()?,
        MemoryScope::Workspace => tx
            .query_row(
                "SELECT id, scope, content, provenance, approved_at, source_session_id, updated_at
                 FROM memories
                 WHERE scope = 'workspace' AND workspace_key = ?1 AND content = ?2",
                params![ws_key, content],
                read_memory_row,
            )
            .optional()?,
    };
    raw.map(parse_stored_row).transpose()
}

fn count_memories_in_scope(
    tx: &Transaction<'_>,
    scope: MemoryScope,
    ws_key: Option<&str>,
) -> Result<usize, CoreError> {
    let count: i64 = match scope {
        MemoryScope::Global => tx.query_row(
            "SELECT COUNT(*) FROM memories WHERE scope = 'global'",
            [],
            |r| r.get(0),
        )?,
        MemoryScope::Workspace => tx.query_row(
            "SELECT COUNT(*) FROM memories WHERE scope = 'workspace' AND workspace_key = ?1",
            params![ws_key],
            |r| r.get(0),
        )?,
    };
    usize::try_from(count)
        .map_err(|_| CoreError::InvalidData(format!("invalid negative memory count: {count}")))
}

fn resolve_visible_memory(
    tx: &Transaction<'_>,
    ws_key: &str,
    prefix: &str,
) -> Result<StoredMemoryRow, CoreError> {
    let mut stmt = tx.prepare(
        "SELECT id, scope, content, provenance, approved_at, source_session_id, updated_at
         FROM memories
         WHERE (scope = 'global' OR (scope = 'workspace' AND workspace_key = ?1))
           AND substr(id, 1, length(?2)) = ?2
         LIMIT 2",
    )?;
    let rows = stmt.query_map(params![ws_key, prefix], read_memory_row)?;
    let mut matches = Vec::new();
    for row in rows {
        matches.push(parse_stored_row(row?)?);
    }

    match matches.len() {
        0 => Err(CoreError::InvalidData(format!(
            "memory not found: '{prefix}'"
        ))),
        1 => matches
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Internal("missing matched memory row".to_string())),
        _ => Err(CoreError::InvalidData(format!(
            "memory id prefix '{prefix}' is ambiguous"
        ))),
    }
}

fn validate_id_prefix(id_prefix: &str) -> Result<&str, CoreError> {
    let trimmed = id_prefix.trim();
    if trimmed.chars().count() < MIN_ID_PREFIX_CHARS {
        return Err(CoreError::InvalidData(format!(
            "memory id prefix must be at least {MIN_ID_PREFIX_CHARS} characters"
        )));
    }
    Ok(trimmed)
}

fn build_fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .take(MAX_FTS_TERMS)
        .map(|term| format!("\"{term}\""))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

const fn is_approved(provenance: MemoryProvenance, approved_at: Option<i64>) -> bool {
    matches!(provenance, MemoryProvenance::User) || approved_at.is_some()
}

const fn provenance_rank(provenance: MemoryProvenance) -> u8 {
    match provenance {
        MemoryProvenance::ExternalTainted => 0,
        MemoryProvenance::VerifiedTurn => 1,
        MemoryProvenance::User => 2,
    }
}

const fn stronger_provenance(a: MemoryProvenance, b: MemoryProvenance) -> MemoryProvenance {
    if provenance_rank(b) > provenance_rank(a) {
        b
    } else {
        a
    }
}

const fn scope_to_str(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::Global => "global",
        MemoryScope::Workspace => "workspace",
    }
}

fn scope_from_str(s: &str) -> Result<MemoryScope, CoreError> {
    match s {
        "global" => Ok(MemoryScope::Global),
        "workspace" => Ok(MemoryScope::Workspace),
        other => Err(CoreError::InvalidData(format!(
            "unknown memory scope in SQLite: '{other}'"
        ))),
    }
}

const fn provenance_to_str(provenance: MemoryProvenance) -> &'static str {
    match provenance {
        MemoryProvenance::User => "user",
        MemoryProvenance::VerifiedTurn => "verified_turn",
        MemoryProvenance::ExternalTainted => "external_tainted",
    }
}

fn provenance_from_str(s: &str) -> Result<MemoryProvenance, CoreError> {
    match s {
        "user" => Ok(MemoryProvenance::User),
        "verified_turn" => Ok(MemoryProvenance::VerifiedTurn),
        "external_tainted" => Ok(MemoryProvenance::ExternalTainted),
        other => Err(CoreError::InvalidData(format!(
            "unknown memory provenance in SQLite: '{other}'"
        ))),
    }
}
