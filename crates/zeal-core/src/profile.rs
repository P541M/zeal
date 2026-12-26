//! Local-first developer activity & 90-day token contribution heatmap engine (§10.4).

use crate::CoreError;
use crate::store::EventStore;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
use zeal_protocol::{
    ActivityKind, BackendKind, DailyActivityBucket, NamedCount, ProfileStats, UsageRow,
};

/// Default number of days displayed on the heatmap grid when `days == 0` (`All`).
const DEFAULT_HEATMAP_DAYS: u32 = 90;

/// Maximum number of top targets returned for skills and MCP servers.
const TOP_TARGETS_LIMIT: i64 = 10;

/// Pseudo-token weight per turn when a day has only tokenless ACP turns.
const ACP_TURN_WEIGHT: u64 = 1_000;

const DAY_SECS: i64 = 86_400;

/// Days read for the streak. Only a streak that fills them all needs a longer look back.
const STREAK_DAYS: u32 = 366;

const MAX_STREAK_DAYS: u32 = 36_600;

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
    /// Use the host OS local timezone via SQLite's local time modifiers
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
        days.min(STREAK_DAYS)
    };

    store.with_conn(|conn| {
        // The streak looks further back than the heatmap, with the same query.
        let mut boundaries = day_boundaries(conn, schedule, now_unix, STREAK_DAYS)?;
        let mut buckets = daily_buckets(conn, &boundaries)?;
        if buckets.iter().all(is_active)
            && let Some(all_days) = days_since_first_use(conn, now_unix)?
            && all_days > STREAK_DAYS
        {
            boundaries = day_boundaries(conn, schedule, now_unix, all_days)?;
            buckets = daily_buckets(conn, &boundaries)?;
        }
        let streak_days = match boundaries.last() {
            Some(today) => {
                let active: BTreeSet<String> = buckets
                    .iter()
                    .filter(|b| is_active(b))
                    .map(|b| b.day.clone())
                    .collect();
                compute_streak(&active, &today.day)
            }
            None => 0,
        };

        let shown_from = buckets.len().saturating_sub(heatmap_days as usize);
        let mut daily_heatmap = buckets.split_off(shown_from);
        assign_intensities(&mut daily_heatmap);
        let stats_since_unix = if days == 0 {
            0
        } else {
            boundaries.get(shown_from).map_or(0, |b| b.start_unix)
        };

        // Usage by backend and by model.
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

        // Activity counters (skill_call, subagent_call, mcp_call) + top targets.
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
            days: if days == 0 { 0 } else { heatmap_days },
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

/// Splits time into the last `count` calendar days up to the one that holds `now_unix`.
fn day_boundaries(
    conn: &rusqlite::Connection,
    schedule: &DaySchedule,
    now_unix: i64,
    count: u32,
) -> Result<Vec<DayBoundary>, CoreError> {
    let today = match schedule {
        DaySchedule::Explicit(boundaries) => return Ok(boundaries.clone()),
        DaySchedule::FixedOffsetSecs(offset) => {
            now_unix.saturating_add(*offset).div_euclid(DAY_SECS)
        }
        DaySchedule::Local => {
            let label: String = conn.query_row(
                "SELECT date(?1, 'unixepoch', 'localtime')",
                params![now_unix],
                |r| r.get(0),
            )?;
            parse_ymd_to_unix_days(&label)
                .ok_or_else(|| CoreError::InvalidData(format!("invalid date '{label}'")))?
        }
    };

    // SQLite knows the rules of the system's time zone; this statement reads no table.
    let mut local_midnight = conn.prepare("SELECT CAST(strftime('%s', ?1, 'utc') AS INTEGER)")?;
    let mut start_of =
        |day: i64| -> Result<i64, CoreError> {
            match schedule {
                DaySchedule::FixedOffsetSecs(offset) => Ok(day * DAY_SECS - offset),
                _ => Ok(local_midnight
                    .query_row(params![format_ymd_from_unix_days(day)], |r| r.get(0))?),
            }
        };
    let first = today - i64::from(count.saturating_sub(1));
    let mut start_unix = start_of(first)?;
    let mut out = Vec::with_capacity(count as usize);
    for day in first..=today {
        let end_unix = start_of(day + 1)?;
        out.push(DayBoundary {
            day: format_ymd_from_unix_days(day),
            start_unix,
            end_unix,
        });
        start_unix = end_unix;
    }
    Ok(out)
}

/// Days from the first row of the ledger until now, or `None` if it is empty.
fn days_since_first_use(
    conn: &rusqlite::Connection,
    now_unix: i64,
) -> Result<Option<u32>, CoreError> {
    let first: Option<i64> =
        conn.query_row("SELECT MIN(created_at) FROM usage_ledger", [], |r| r.get(0))?;
    // Two more, for the partial days at both ends.
    Ok(first.map(|at| {
        let days = now_unix.saturating_sub(at).div_euclid(DAY_SECS) + 2;
        u32::try_from(days).unwrap_or(0).min(MAX_STREAK_DAYS)
    }))
}

/// Reads the ledger of all `boundaries` with one indexed range query.
fn daily_buckets(
    conn: &rusqlite::Connection,
    boundaries: &[DayBoundary],
) -> Result<Vec<DailyActivityBucket>, CoreError> {
    let (Some(first), Some(last)) = (boundaries.first(), boundaries.last()) else {
        return Ok(Vec::new());
    };
    // Days start at whole quarters of an hour in every time zone, so no group spans two days.
    let mut stmt = conn.prepare(
        "SELECT
            MIN(created_at),
            agent_backend,
            session_id,
            SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)),
            SUM(turn_count)
         FROM usage_ledger
         WHERE created_at >= ?1 AND created_at < ?2
         GROUP BY (created_at - ?1) / 900, agent_backend, session_id",
    )?;
    let points = stmt
        .query_map(params![first.start_unix, last.end_unix], |r| {
            Ok(RawLedgerPoint {
                created_at: r.get(0)?,
                backend: r.get(1)?,
                session_id: r.get(2)?,
                total_tokens: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                turn_count: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(compute_buckets_from_boundaries(&points, boundaries))
}

fn is_active(bucket: &DailyActivityBucket) -> bool {
    bucket_weight(bucket) > 0
}

/// Pure function: buckets raw ledger points into explicit `[start_unix, end_unix)`
/// day boundaries in ascending order (including 23-hour spring-forward and 25-hour
/// fall-back DST days).
#[must_use]
pub fn compute_buckets_from_boundaries(
    rows: &[RawLedgerPoint],
    boundaries: &[DayBoundary],
) -> Vec<DailyActivityBucket> {
    #[derive(Clone, Default)]
    struct Day<'a> {
        total_tokens: u64,
        turn_count: u64,
        sessions: BTreeSet<&'a str>,
        backend_weights: BTreeMap<&'a str, u64>,
    }

    let mut days = vec![Day::default(); boundaries.len()];
    for row in rows {
        let after = boundaries.partition_point(|b| b.start_unix <= row.created_at);
        let Some(index) = after.checked_sub(1) else {
            continue;
        };
        if row.created_at >= boundaries[index].end_unix {
            continue;
        }
        let day = &mut days[index];
        day.total_tokens = day.total_tokens.saturating_add(row.total_tokens);
        day.turn_count = day.turn_count.saturating_add(row.turn_count);
        day.sessions.insert(&row.session_id);
        let weight = day.backend_weights.entry(&row.backend).or_insert(0);
        *weight = weight.saturating_add(usage_weight(row.total_tokens, row.turn_count));
    }

    let mut out: Vec<DailyActivityBucket> = boundaries
        .iter()
        .zip(days)
        .map(|(boundary, day)| DailyActivityBucket {
            day: boundary.day.clone(),
            total_tokens: day.total_tokens,
            turn_count: day.turn_count,
            session_count: u32::try_from(day.sessions.len()).unwrap_or(u32::MAX),
            top_backend: day
                .backend_weights
                .into_iter()
                .max_by(|(a_name, a), (b_name, b)| a.cmp(b).then_with(|| b_name.cmp(a_name)))
                .map(|(name, _)| name.to_string()),
            intensity: 0,
        })
        .collect();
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
    usage_weight(b.total_tokens, b.turn_count)
}

fn usage_weight(tokens: u64, turns: u64) -> u64 {
    if tokens > 0 {
        tokens
    } else {
        turns.saturating_mul(ACP_TURN_WEIGHT)
    }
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
