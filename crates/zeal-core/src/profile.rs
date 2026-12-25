//! Local-first developer activity & 90-day token contribution heatmap engine (§10.4).

use crate::CoreError;
use crate::store::EventStore;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use zeal_protocol::{
    ActivityKind, BackendKind, DailyActivityBucket, NamedCount, ProfileStats, UsageRow,
};

/// Default number of days displayed on the heatmap grid when `days == 0` (`All`).
const DEFAULT_HEATMAP_DAYS: u32 = 90;

/// Maximum number of top targets returned for skills and MCP servers.
const TOP_TARGETS_LIMIT: i64 = 10;

/// Pseudo-token weight per turn when a day has only tokenless ACP turns.
const ACP_TURN_WEIGHT: u64 = 1_000;

/// Explicit half-open `[start_unix, end_unix)` timestamp window for one local calendar day.
///
/// Allows deterministic tests across DST transitions (23-hour spring-forward
/// and 25-hour fall-back days) without mutating process timezone state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayBoundary {
    pub day: String,
    pub start_unix: i64,
    pub end_unix: i64,
}

/// Controls how timestamps are mapped to calendar days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaySchedule {
    /// Use the host OS local timezone via SQLite's `'localtime'` modifier
    /// (handles daylight-saving transitions automatically).
    Local,
    /// Use a fixed UTC offset in seconds (deterministic in tests).
    FixedOffsetSecs(i64),
    /// Use explicit `[start_unix, end_unix)` day boundaries (deterministic DST tests).
    Explicit(Vec<DayBoundary>),
}

/// One raw ledger data point used by pure boundary bucketing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLedgerPoint {
    pub created_at: i64,
    pub backend: String,
    pub session_id: String,
    pub total_tokens: u64,
    pub turn_count: u64,
}

/// Computes [`ProfileStats`] for `days` (`0` means all time) using the user's
/// local timezone for day boundaries.
pub fn compute_profile_stats(
    store: &EventStore,
    days: u32,
    now_unix: i64,
) -> Result<ProfileStats, CoreError> {
    compute_profile_stats_with_schedule(store, days, now_unix, &DaySchedule::Local)
}

/// Computes [`ProfileStats`] using an explicit [`DaySchedule`].
pub fn compute_profile_stats_with_schedule(
    store: &EventStore,
    days: u32,
    now_unix: i64,
    schedule: &DaySchedule,
) -> Result<ProfileStats, CoreError> {
    let heatmap_days = if days == 0 {
        DEFAULT_HEATMAP_DAYS
    } else {
        days.clamp(1, 366)
    };

    store.with_conn(|conn| {
        // 1. Resolve calendar day labels and query start boundary.
        let (day_labels, today_label, query_since_unix, stats_since_unix) = match schedule {
            DaySchedule::Local => {
                let today: String = conn.query_row(
                    "SELECT date(?1, 'unixepoch', 'localtime')",
                    params![now_unix],
                    |r| r.get(0),
                )?;
                let labels = build_calendar_window(&today, heatmap_days)?;
                // Subtract 1 extra day as a DST safety margin for the indexed WHERE clause;
                // exact day filtering happens on the grouped `day_key`.
                let window_since: i64 = if days == 0 {
                    0
                } else {
                    now_unix.saturating_sub(i64::from(heatmap_days + 1) * 86_400)
                };
                let heatmap_since = now_unix.saturating_sub(i64::from(heatmap_days + 1) * 86_400);
                (labels, today, heatmap_since, window_since)
            }
            DaySchedule::FixedOffsetSecs(offset) => {
                let today_num = (now_unix.saturating_add(*offset)).div_euclid(86_400);
                let today = format_ymd_from_unix_days(today_num);
                let labels = build_calendar_window(&today, heatmap_days)?;
                let first_day_num = today_num - i64::from(heatmap_days - 1);
                let heatmap_since = first_day_num * 86_400 - *offset;
                let stats_since = if days == 0 { 0 } else { heatmap_since };
                (labels, today, heatmap_since, stats_since)
            }
            DaySchedule::Explicit(boundaries) => {
                let labels: Vec<String> = boundaries.iter().map(|b| b.day.clone()).collect();
                let today = labels
                    .last()
                    .cloned()
                    .unwrap_or_else(|| format_ymd_from_unix_days(now_unix.div_euclid(86_400)));
                let heatmap_since = boundaries.first().map_or(0, |b| b.start_unix);
                let stats_since = if days == 0 { 0 } else { heatmap_since };
                (labels, today, heatmap_since, stats_since)
            }
        };

        // 2. Build daily heatmap buckets using ONE indexed grouped query (or explicit boundaries).
        let (mut daily_heatmap, active_days) = match schedule {
            DaySchedule::Local => {
                let mut stmt = conn.prepare(
                    "SELECT
                        date(created_at, 'unixepoch', 'localtime') AS day_key,
                        agent_backend,
                        COALESCE(SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)), 0),
                        COALESCE(SUM(turn_count), 0),
                        COUNT(DISTINCT session_id)
                     FROM usage_ledger
                     WHERE created_at >= ?1
                     GROUP BY day_key, agent_backend",
                )?;
                let rows = stmt
                    .query_map(params![query_since_unix], read_grouped_day_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                // Also collect distinct active days for streak computation (indexed scan).
                let streak_since = now_unix.saturating_sub(366 * 86_400);
                let mut streak_stmt = conn.prepare(
                    "SELECT DISTINCT date(created_at, 'unixepoch', 'localtime')
                     FROM usage_ledger
                     WHERE created_at >= ?1",
                )?;
                let active: BTreeSet<String> = streak_stmt
                    .query_map(params![streak_since], |r| r.get::<_, String>(0))?
                    .collect::<Result<BTreeSet<_>, _>>()?;
                (assemble_buckets(&day_labels, &rows), active)
            }
            DaySchedule::FixedOffsetSecs(offset) => {
                let mut stmt = conn.prepare(
                    "SELECT
                        date(created_at + ?2, 'unixepoch') AS day_key,
                        agent_backend,
                        COALESCE(SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)), 0),
                        COALESCE(SUM(turn_count), 0),
                        COUNT(DISTINCT session_id)
                     FROM usage_ledger
                     WHERE created_at >= ?1
                     GROUP BY day_key, agent_backend",
                )?;
                let rows = stmt
                    .query_map(params![query_since_unix, *offset], read_grouped_day_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                let streak_since = now_unix.saturating_sub(366 * 86_400);
                let mut streak_stmt = conn.prepare(
                    "SELECT DISTINCT date(created_at + ?2, 'unixepoch')
                     FROM usage_ledger
                     WHERE created_at >= ?1",
                )?;
                let active: BTreeSet<String> = streak_stmt
                    .query_map(params![streak_since, *offset], |r| r.get::<_, String>(0))?
                    .collect::<Result<BTreeSet<_>, _>>()?;
                (assemble_buckets(&day_labels, &rows), active)
            }
            DaySchedule::Explicit(boundaries) => {
                let max_end = boundaries.last().map_or(i64::MAX, |b| b.end_unix);
                let mut stmt = conn.prepare(
                    "SELECT
                        created_at,
                        agent_backend,
                        session_id,
                        COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0),
                        turn_count
                     FROM usage_ledger
                     WHERE created_at >= ?1 AND created_at < ?2",
                )?;
                let points: Vec<RawLedgerPoint> = stmt
                    .query_map(params![query_since_unix, max_end], |r| {
                        let created_at: i64 = r.get(0)?;
                        let backend: String = r.get(1)?;
                        let session_id: String = r.get(2)?;
                        let tokens: i64 = r.get(3)?;
                        let turns: i64 = r.get(4)?;
                        Ok(RawLedgerPoint {
                            created_at,
                            backend,
                            session_id,
                            total_tokens: u64::try_from(tokens).unwrap_or(0),
                            turn_count: u64::try_from(turns).unwrap_or(0),
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let buckets = compute_buckets_from_boundaries(&points, boundaries);
                let active: BTreeSet<String> = buckets
                    .iter()
                    .filter(|b| b.total_tokens > 0 || b.turn_count > 0)
                    .map(|b| b.day.clone())
                    .collect();
                (buckets, active)
            }
        };

        assign_intensities(&mut daily_heatmap);
        let streak_days = compute_streak(&active_days, &today_label);

        // 3. Usage breakdown: by_backend and by_model in two indexed grouped queries.
        let by_backend = query_usage_grouped_by_backend(conn, stats_since_unix)?;
        let by_model = query_usage_grouped_by_model(conn, stats_since_unix)?;

        let mut total_tokens: u64 = 0;
        let mut total_turns: u64 = 0;
        let mut total_cost_micros: Option<u64> = None;
        for row in &by_backend {
            let row_tokens = row
                .input_tokens
                .unwrap_or(0)
                .saturating_add(row.output_tokens.unwrap_or(0));
            total_tokens = total_tokens.saturating_add(row_tokens);
            total_turns = total_turns.saturating_add(row.turns);
            if let Some(cost) = row.cost_micros {
                total_cost_micros = Some(total_cost_micros.unwrap_or(0).saturating_add(cost));
            }
        }

        // 4. Activity counters (skill_call, subagent_call, mcp_call) + top targets.
        let mut skill_calls: u64 = 0;
        let mut subagent_calls: u64 = 0;
        let mut mcp_calls: u64 = 0;
        {
            let mut stmt = conn.prepare(
                "SELECT kind, COUNT(*)
                 FROM activity_events
                 WHERE created_at >= ?1
                 GROUP BY kind",
            )?;
            let rows = stmt.query_map(params![stats_since_unix], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (kind, count) = row?;
                let count = u64::try_from(count).unwrap_or(0);
                match kind.as_str() {
                    "skill_call" => skill_calls = count,
                    "subagent_call" => subagent_calls = count,
                    "mcp_call" => mcp_calls = count,
                    _ => {}
                }
            }
        }

        let top_skills = query_top_targets(conn, ActivityKind::SkillCall, stats_since_unix)?;
        let top_mcp = query_top_targets(conn, ActivityKind::McpCall, stats_since_unix)?;

        Ok(ProfileStats {
            days,
            total_tokens,
            total_turns,
            total_cost_micros,
            streak_days,
            daily_heatmap,
            by_backend,
            by_model,
            skill_calls,
            subagent_calls,
            mcp_calls,
            top_skills,
            top_mcp,
        })
    })
}

/// Pure function: buckets raw ledger points into explicit `[start_unix, end_unix)`
/// day boundaries (including 23-hour spring-forward and 25-hour fall-back DST days).
#[must_use]
pub fn compute_buckets_from_boundaries(
    rows: &[RawLedgerPoint],
    boundaries: &[DayBoundary],
) -> Vec<DailyActivityBucket> {
    let mut out = Vec::with_capacity(boundaries.len());
    for boundary in boundaries {
        let mut total_tokens: u64 = 0;
        let mut turn_count: u64 = 0;
        let mut sessions: BTreeSet<&str> = BTreeSet::new();
        let mut backend_weights: BTreeMap<&str, u64> = BTreeMap::new();

        for row in rows {
            if row.created_at >= boundary.start_unix && row.created_at < boundary.end_unix {
                total_tokens = total_tokens.saturating_add(row.total_tokens);
                turn_count = turn_count.saturating_add(row.turn_count);
                sessions.insert(&row.session_id);
                let w = if row.total_tokens > 0 {
                    row.total_tokens
                } else {
                    row.turn_count.saturating_mul(ACP_TURN_WEIGHT)
                };
                let entry = backend_weights.entry(&row.backend).or_insert(0);
                *entry = entry.saturating_add(w);
            }
        }

        let top_backend = backend_weights
            .into_iter()
            .max_by(|(a_name, a_w), (b_name, b_w)| a_w.cmp(b_w).then_with(|| b_name.cmp(a_name)))
            .map(|(name, _)| name.to_string());

        out.push(DailyActivityBucket {
            day: boundary.day.clone(),
            total_tokens,
            turn_count,
            session_count: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
            top_backend,
            intensity: 0,
        });
    }
    assign_intensities(&mut out);
    out
}

/// Pure function: computes the consecutive-day streak ending on `today_day`,
/// or ending on yesterday when `today_day` has no activity yet.
#[must_use]
pub fn compute_streak(active_days: &BTreeSet<String>, today_day: &str) -> u32 {
    let Some(mut cursor) = (if active_days.contains(today_day) {
        Some(today_day.to_string())
    } else {
        prev_calendar_day(today_day).filter(|y| active_days.contains(y))
    }) else {
        return 0;
    };

    let mut streak: u32 = 0;
    while active_days.contains(&cursor) {
        streak = streak.saturating_add(1);
        match prev_calendar_day(&cursor) {
            Some(prev) => cursor = prev,
            None => break,
        }
    }
    streak
}

/// Pure function: assigns quartile intensity levels (`0..=4`) across `buckets`.
///
/// Days with zero tokens and zero turns stay `0`. Days with only tokenless ACP
/// turns (`total_tokens == 0 && turn_count > 0`) use `turn_count * 1000`
/// pseudo-weight so they always receive intensity `1..=4`.
pub fn assign_intensities(buckets: &mut [DailyActivityBucket]) {
    let mut weights: Vec<u64> = buckets
        .iter()
        .map(bucket_weight)
        .filter(|&w| w > 0)
        .collect();
    if weights.is_empty() {
        for b in buckets.iter_mut() {
            b.intensity = 0;
        }
        return;
    }
    weights.sort_unstable();
    let len = weights.len();
    let q1 = weights[(len - 1) / 4];
    let q2 = weights[(len - 1) / 2];
    let q3 = weights[((len - 1) * 3) / 4];

    for b in buckets.iter_mut() {
        let w = bucket_weight(b);
        b.intensity = if w == 0 {
            0
        } else if w <= q1 {
            1
        } else if w <= q2 {
            2
        } else if w <= q3 {
            3
        } else {
            4
        };
    }
}

fn bucket_weight(b: &DailyActivityBucket) -> u64 {
    if b.total_tokens > 0 {
        b.total_tokens
    } else {
        b.turn_count.saturating_mul(ACP_TURN_WEIGHT)
    }
}

type GroupedDayRow = (String, String, u64, u64, u32);

fn read_grouped_day_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupedDayRow> {
    let day: String = row.get(0)?;
    let backend: String = row.get(1)?;
    let tokens: i64 = row.get(2)?;
    let turns: i64 = row.get(3)?;
    let sessions: i64 = row.get(4)?;
    Ok((
        day,
        backend,
        u64::try_from(tokens).unwrap_or(0),
        u64::try_from(turns).unwrap_or(0),
        u32::try_from(sessions).unwrap_or(u32::MAX),
    ))
}

fn assemble_buckets(day_labels: &[String], rows: &[GroupedDayRow]) -> Vec<DailyActivityBucket> {
    struct DayAcc {
        total_tokens: u64,
        turn_count: u64,
        session_count: u32,
        backend_weights: BTreeMap<String, u64>,
    }

    let mut by_day: HashMap<&str, DayAcc> = HashMap::new();
    for (day, backend, tokens, turns, sessions) in rows {
        let acc = by_day.entry(day.as_str()).or_insert_with(|| DayAcc {
            total_tokens: 0,
            turn_count: 0,
            session_count: 0,
            backend_weights: BTreeMap::new(),
        });
        acc.total_tokens = acc.total_tokens.saturating_add(*tokens);
        acc.turn_count = acc.turn_count.saturating_add(*turns);
        acc.session_count = acc.session_count.max(*sessions);
        let w = if *tokens > 0 {
            *tokens
        } else {
            turns.saturating_mul(ACP_TURN_WEIGHT)
        };
        let entry = acc.backend_weights.entry(backend.clone()).or_insert(0);
        *entry = entry.saturating_add(w);
    }

    day_labels
        .iter()
        .map(|day| {
            if let Some(acc) = by_day.get(day.as_str()) {
                let top_backend = acc
                    .backend_weights
                    .iter()
                    .max_by(|(a_name, a_w), (b_name, b_w)| {
                        a_w.cmp(b_w).then_with(|| b_name.cmp(a_name))
                    })
                    .map(|(name, _)| name.clone());
                DailyActivityBucket {
                    day: day.clone(),
                    total_tokens: acc.total_tokens,
                    turn_count: acc.turn_count,
                    session_count: acc.session_count,
                    top_backend,
                    intensity: 0,
                }
            } else {
                DailyActivityBucket {
                    day: day.clone(),
                    total_tokens: 0,
                    turn_count: 0,
                    session_count: 0,
                    top_backend: None,
                    intensity: 0,
                }
            }
        })
        .collect()
}

fn query_usage_grouped_by_backend(
    conn: &rusqlite::Connection,
    since_unix: i64,
) -> Result<Vec<UsageRow>, CoreError> {
    let mut stmt = conn.prepare(
        "SELECT
            agent_backend,
            COALESCE(SUM(turn_count), 0),
            COALESCE(SUM(CASE WHEN turn_count > 0 AND incomplete != 0 THEN turn_count ELSE 0 END), 0),
            SUM(input_tokens),
            SUM(cached_tokens),
            SUM(output_tokens),
            SUM(cost_micros),
            MAX(incomplete)
         FROM usage_ledger
         WHERE created_at >= ?1
         GROUP BY agent_backend
         ORDER BY COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0) DESC,
                  agent_backend ASC",
    )?;
    let rows = stmt
        .query_map(params![since_unix], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, bool>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::with_capacity(rows.len());
    for (backend_str, turns, inc, input, cached, output, cost, has_gaps) in rows {
        out.push(UsageRow {
            backend: parse_backend_kind(&backend_str)?,
            provider: None,
            model: None,
            turns: to_u64(turns)?,
            incomplete_turns: to_u64(inc)?,
            has_gaps,
            input_tokens: input.map(to_u64).transpose()?,
            cached_tokens: cached.map(to_u64).transpose()?,
            output_tokens: output.map(to_u64).transpose()?,
            cost_micros: cost.map(to_u64).transpose()?,
        });
    }
    Ok(out)
}

fn query_usage_grouped_by_model(
    conn: &rusqlite::Connection,
    since_unix: i64,
) -> Result<Vec<UsageRow>, CoreError> {
    let mut stmt = conn.prepare(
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
         ORDER BY COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0) DESC,
                  agent_backend ASC, provider ASC, model ASC",
    )?;
    let rows = stmt
        .query_map(params![since_unix], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, bool>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::with_capacity(rows.len());
    for (backend_str, provider, model, turns, inc, input, cached, output, cost, has_gaps) in rows {
        out.push(UsageRow {
            backend: parse_backend_kind(&backend_str)?,
            provider,
            model,
            turns: to_u64(turns)?,
            incomplete_turns: to_u64(inc)?,
            has_gaps,
            input_tokens: input.map(to_u64).transpose()?,
            cached_tokens: cached.map(to_u64).transpose()?,
            output_tokens: output.map(to_u64).transpose()?,
            cost_micros: cost.map(to_u64).transpose()?,
        });
    }
    Ok(out)
}

fn query_top_targets(
    conn: &rusqlite::Connection,
    kind: ActivityKind,
    since_unix: i64,
) -> Result<Vec<NamedCount>, CoreError> {
    let mut stmt = conn.prepare(
        "SELECT target_name, COUNT(*) AS cnt
         FROM activity_events
         WHERE kind = ?1 AND created_at >= ?2
         GROUP BY target_name
         ORDER BY cnt DESC, target_name ASC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![kind.as_str(), since_unix, TOP_TARGETS_LIMIT], |r| {
        let name: String = r.get(0)?;
        let cnt: i64 = r.get(1)?;
        Ok(NamedCount {
            name,
            count: u64::try_from(cnt).unwrap_or(0),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
}

fn to_u64(value: i64) -> Result<u64, CoreError> {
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

/// Builds `days` consecutive `YYYY-MM-DD` labels ending on `today_ymd`.
fn build_calendar_window(today_ymd: &str, days: u32) -> Result<Vec<String>, CoreError> {
    let today_num = parse_ymd_to_unix_days(today_ymd)
        .ok_or_else(|| CoreError::InvalidData(format!("invalid date '{today_ymd}'")))?;
    let start_num = today_num - i64::from(days.saturating_sub(1));
    Ok((start_num..=today_num)
        .map(format_ymd_from_unix_days)
        .collect())
}

/// Returns the previous calendar day (`YYYY-MM-DD`) before `ymd`.
fn prev_calendar_day(ymd: &str) -> Option<String> {
    let num = parse_ymd_to_unix_days(ymd)?;
    Some(format_ymd_from_unix_days(num - 1))
}

/// Parses `YYYY-MM-DD` into days since `1970-01-01` (Howard Hinnant civil algorithm).
fn parse_ymd_to_unix_days(ymd: &str) -> Option<i64> {
    let mut parts = ymd.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Formats days since `1970-01-01` as `YYYY-MM-DD` (Howard Hinnant civil algorithm).
pub(crate) fn format_ymd_from_unix_days(unix_days: i64) -> String {
    let z = unix_days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}
