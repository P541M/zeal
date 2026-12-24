//! Per-turn usage aggregation and SQLite usage ledger.

use crate::CoreError;
use crate::store::{EventStore, now_unix_secs};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;
use zeal_protocol::{BackendKind, UsageRow};

/// Adds up the usage reports of one turn. A field stays `None` until a report contains it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnUsage {
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
    reports: u64,
    gaps: bool,
}

impl TurnUsage {
    /// Adds one provider usage report to this turn's running totals.
    ///
    /// Additions saturate on overflow. A report missing `input` or `output`
    /// marks the turn as having gaps.
    pub fn add(
        &mut self,
        input: Option<u64>,
        cached: Option<u64>,
        output: Option<u64>,
        cost: Option<u64>,
    ) {
        self.reports = self.reports.saturating_add(1);
        if input.is_none() || output.is_none() {
            self.gaps = true;
        }
        add_opt(&mut self.input_tokens, input);
        add_opt(&mut self.cached_tokens, cached);
        add_opt(&mut self.output_tokens, output);
        add_opt(&mut self.cost_micros, cost);
    }

    /// Returns `true` without any report, or if any report lacked input or output.
    #[must_use]
    pub fn has_gaps(&self) -> bool {
        self.reports == 0 || self.gaps
    }
}

/// Values needed to record one row in `usage_ledger`.
#[derive(Debug, Clone, Copy)]
pub struct LedgerEntry<'a> {
    pub session_id: &'a str,
    pub backend: BackendKind,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub usage: &'a TurnUsage,
    pub turn_count: u32,
    pub incomplete: bool,
}

impl EventStore {
    /// Records one usage ledger row for `entry.session_id`.
    ///
    /// Resolves `workspace_id` from `sessions` in the same transaction and fails
    /// with [`CoreError::SessionNotFound`] if the session does not exist.
    pub fn record_usage(&self, entry: &LedgerEntry<'_>) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let workspace_id: String = tx
                .query_row(
                    "SELECT workspace_id FROM sessions WHERE id = ?1",
                    params![entry.session_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| CoreError::SessionNotFound(entry.session_id.to_string()))?;

            let id = Uuid::new_v4().to_string();
            let created_at = now_unix_secs();

            tx.execute(
                "INSERT INTO usage_ledger (
                    id, session_id, workspace_id, agent_backend, provider, model,
                    input_tokens, cached_tokens, output_tokens, cost_micros,
                    turn_count, incomplete, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    entry.session_id,
                    workspace_id,
                    entry.backend.as_str(),
                    entry.provider,
                    entry.model,
                    to_sqlite_opt(entry.usage.input_tokens),
                    to_sqlite_opt(entry.usage.cached_tokens),
                    to_sqlite_opt(entry.usage.output_tokens),
                    to_sqlite_opt(entry.usage.cost_micros),
                    i64::from(entry.turn_count),
                    i64::from(entry.incomplete),
                    created_at,
                ],
            )?;

            tx.commit()?;
            Ok(())
        })
    }

    /// Returns usage totals grouped by backend, provider, and model since `since_unix`,
    /// ordered by most input tokens first.
    pub fn usage_totals(
        &self,
        session_id: Option<&str>,
        since_unix: i64,
    ) -> Result<Vec<UsageRow>, CoreError> {
        self.with_conn(|conn| {
            let sql = if session_id.is_some() {
                "SELECT
                    agent_backend,
                    provider,
                    model,
                    COALESCE(SUM(turn_count), 0),
                    COALESCE(SUM(CASE WHEN turn_count > 0 AND incomplete != 0 THEN turn_count ELSE 0 END), 0),
                    SUM(input_tokens),
                    SUM(cached_tokens),
                    SUM(output_tokens),
                    SUM(cost_micros),
                    MAX(incomplete)
                 FROM usage_ledger
                 WHERE created_at >= ?1 AND session_id = ?2
                 GROUP BY agent_backend, provider, model
                 ORDER BY SUM(input_tokens) IS NULL ASC, SUM(input_tokens) DESC,
                          agent_backend ASC, provider ASC, model ASC"
            } else {
                "SELECT
                    agent_backend,
                    provider,
                    model,
                    COALESCE(SUM(turn_count), 0),
                    COALESCE(SUM(CASE WHEN turn_count > 0 AND incomplete != 0 THEN turn_count ELSE 0 END), 0),
                    SUM(input_tokens),
                    SUM(cached_tokens),
                    SUM(output_tokens),
                    SUM(cost_micros),
                    MAX(incomplete)
                 FROM usage_ledger
                 WHERE created_at >= ?1
                 GROUP BY agent_backend, provider, model
                 ORDER BY SUM(input_tokens) IS NULL ASC, SUM(input_tokens) DESC,
                          agent_backend ASC, provider ASC, model ASC"
            };

            let mut stmt = conn.prepare(sql)?;
            let raw_rows: Vec<RawUsageRow> = if let Some(sid) = session_id {
                stmt.query_map(params![since_unix, sid], read_usage_row)?
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                stmt.query_map(params![since_unix], read_usage_row)?
                    .collect::<Result<Vec<_>, _>>()?
            };

            raw_rows.into_iter().map(usage_row_from_raw).collect()
        })
    }
}

type RawUsageRow = (
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    bool,
);

fn read_usage_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawUsageRow> {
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
    ))
}

fn usage_row_from_raw(raw: RawUsageRow) -> Result<UsageRow, CoreError> {
    let (
        backend_str,
        provider,
        model,
        turns,
        incomplete_turns,
        input_tokens,
        cached_tokens,
        output_tokens,
        cost_micros,
        has_gaps,
    ) = raw;

    Ok(UsageRow {
        backend: parse_backend_kind(&backend_str)?,
        provider,
        model,
        turns: from_sqlite_u64(turns)?,
        incomplete_turns: from_sqlite_u64(incomplete_turns)?,
        has_gaps,
        input_tokens: input_tokens.map(from_sqlite_u64).transpose()?,
        cached_tokens: cached_tokens.map(from_sqlite_u64).transpose()?,
        output_tokens: output_tokens.map(from_sqlite_u64).transpose()?,
        cost_micros: cost_micros.map(from_sqlite_u64).transpose()?,
    })
}

fn add_opt(slot: &mut Option<u64>, incoming: Option<u64>) {
    if let Some(value) = incoming {
        *slot = Some(slot.unwrap_or(0).saturating_add(value));
    }
}

fn to_sqlite_opt(value: Option<u64>) -> Option<i64> {
    value.map(|n| i64::try_from(n).unwrap_or(i64::MAX))
}

fn from_sqlite_u64(value: i64) -> Result<u64, CoreError> {
    u64::try_from(value)
        .map_err(|_| CoreError::InvalidData(format!("negative usage value in SQLite: {value}")))
}

fn parse_backend_kind(s: &str) -> Result<BackendKind, CoreError> {
    match s {
        "native" => Ok(BackendKind::Native),
        "claude" => Ok(BackendKind::Claude),
        "codex" => Ok(BackendKind::Codex),
        "acp" => Ok(BackendKind::Acp),
        "echo" => Ok(BackendKind::Echo),
        other => Err(CoreError::InvalidData(format!(
            "unknown agent_backend in SQLite: '{other}'"
        ))),
    }
}
