use rusqlite::{Connection, Result as SqlResult, params, params_from_iter};
use rusqlite::types::Value;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

// Apple Core Data epoch starts 2001-01-01; Unix epoch 1970-01-01.
pub const APPLE_EPOCH_OFFSET: i64 = 978_307_200;

pub const KNOWLEDGE_DB: &str = "Library/Application Support/Knowledge/knowledgeC.db";

// ── Schema ────────────────────────────────────────────────────────────────────

pub fn init_schema(conn: &Connection) -> SqlResult<()> {
    conn.execute_batch("
        PRAGMA journal_mode = WAL;
        PRAGMA busy_timeout = 5000;
        PRAGMA foreign_keys = ON;

        CREATE TABLE IF NOT EXISTS screentime (
            app           TEXT    NOT NULL,
            usage_seconds REAL,
            start_time    INTEGER NOT NULL,
            end_time      INTEGER,
            tz_offset     INTEGER,
            device_id     TEXT    NOT NULL DEFAULT '',
            device_model  TEXT,
            PRIMARY KEY (app, start_time, device_id)
        );
        CREATE INDEX IF NOT EXISTS idx_start_time ON screentime(start_time);

        CREATE TABLE IF NOT EXISTS collection_log (
            id               INTEGER PRIMARY KEY AUTOINCREMENT,
            ran_at           INTEGER NOT NULL,
            records_fetched  INTEGER NOT NULL,
            records_inserted INTEGER NOT NULL,
            error            TEXT
        );

        CREATE TABLE IF NOT EXISTS app_names (
            bundle_id    TEXT PRIMARY KEY,
            display_name TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS device_names (
            device_id    TEXT PRIMARY KEY,
            display_name TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS app_categories (
            app_id   TEXT NOT NULL PRIMARY KEY,
            category TEXT NOT NULL DEFAULT 'Other'
        );

        CREATE TABLE IF NOT EXISTS custom_categories (
            name TEXT PRIMARY KEY
        );
    ")?;

    // Migrate: add per-source columns to collection_log if they don't exist yet.
    // ALTER TABLE ADD COLUMN fails silently when the column is already present.
    for sql in &[
        "ALTER TABLE collection_log ADD COLUMN mac_fetched   INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE collection_log ADD COLUMN mac_inserted  INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE collection_log ADD COLUMN biome_fetched  INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE collection_log ADD COLUMN biome_inserted INTEGER NOT NULL DEFAULT 0",
    ] {
        let _ = conn.execute(sql, []);
    }

    // Seed built-in catalogue (INSERT OR IGNORE preserves user overrides).
    seed_catalogue(conn)?;

    Ok(())
}

fn seed_catalogue(conn: &Connection) -> SqlResult<()> {
    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO app_categories (app_id, category) VALUES (?1, ?2)"
    )?;
    for (app_id, category) in crate::catalogue::entries() {
        stmt.execute(params![app_id, category])?;
    }
    Ok(())
}

// ── Query result types ────────────────────────────────────────────────────────

#[derive(Serialize, Clone, Default)]
pub struct AppRow {
    pub app:          String,
    pub display_name: String,
    pub by_device:    HashMap<String, i64>,
}

#[derive(Serialize)]
pub struct ScreentimeResult {
    pub apps:        Vec<AppRow>,
    pub dedup_total: i64,   // union of all intervals across devices for the period
}

#[derive(Serialize, Clone, Default)]
pub struct DayRow {
    pub date:        String,
    pub by_device:   HashMap<String, i64>,
    pub dedup_total: i64,   // union of all intervals for this day
}

#[derive(Serialize)]
pub struct DailyResult {
    pub days: Vec<DayRow>,
}

#[derive(Serialize, Clone, Default)]
pub struct HourRow {
    pub hour:       i64,
    pub by_device:  HashMap<String, i64>,
    pub dedup_secs: i64,  // average deduplicated seconds per day for this hour
}

#[derive(Serialize)]
pub struct HourlyResult {
    pub hours:    Vec<HourRow>,
    pub num_days: i64,
}

#[derive(Serialize, Clone)]
pub struct DeviceInfo {
    pub device_id:    String,
    pub device_type:  String,   // "mac" | "iphone" | "ipad"
    pub display_name: String,
}

#[derive(Serialize)]
pub struct DevicesResult {
    pub devices: Vec<DeviceInfo>,
}

#[derive(Serialize)]
pub struct CollectionLogEntry {
    pub ran_at:        i64,
    pub fetched:       i64,
    pub inserted:      i64,
    pub mac_fetched:   i64,
    pub mac_inserted:  i64,
    pub biome_fetched:  i64,
    pub biome_inserted: i64,
    pub error:         Option<String>,
}

#[derive(Serialize)]
pub struct CollectionLogResult {
    pub runs: Vec<CollectionLogEntry>,
}

// ── Interval-union helpers ────────────────────────────────────────────────────

/// Merge a list of `(start, end)` intervals and return the total deduplicated
/// duration in seconds. Intervals need not be sorted on entry.
fn merge_intervals(mut ivs: Vec<(i64, i64)>) -> i64 {
    if ivs.is_empty() { return 0; }
    ivs.sort_unstable_by_key(|&(s, _)| s);
    let mut total = 0i64;
    let (mut cs, mut ce) = ivs[0];
    for (s, e) in ivs.into_iter().skip(1) {
        if s <= ce { ce = ce.max(e); }
        else { total += ce - cs; cs = s; ce = e; }
    }
    total + (ce - cs)
}

/// Fetch every (start_time, effective_end_time) interval in [from, to],
/// grouped by local date string "YYYY-MM-DD".
/// `effective_end = COALESCE(end_time, start_time + CAST(usage_seconds AS INTEGER))`
fn fetch_intervals_by_day(
    conn: &Connection, from: i64, to: i64,
) -> SqlResult<HashMap<String, Vec<(i64, i64)>>> {
    let mut stmt = conn.prepare(
        "SELECT DATE(start_time, 'unixepoch', 'localtime'), \
         start_time, \
         COALESCE(end_time, start_time + CAST(usage_seconds AS INTEGER)) \
         FROM screentime \
         WHERE start_time >= ?1 AND start_time <= ?2 \
           AND app IS NOT NULL AND usage_seconds > 0"
    )?;
    let mut map: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    let rows = stmt.query_map(params![from, to], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;
    for (day, s, e) in rows {
        map.entry(day).or_default().push((s, e));
    }
    Ok(map)
}

/// Total deduplicated duration for [from, to] across all devices.
fn fetch_dedup_total(conn: &Connection, from: i64, to: i64) -> SqlResult<i64> {
    let mut stmt = conn.prepare(
        "SELECT start_time, \
         COALESCE(end_time, start_time + CAST(usage_seconds AS INTEGER)) \
         FROM screentime \
         WHERE start_time >= ?1 AND start_time <= ?2 \
           AND app IS NOT NULL AND usage_seconds > 0"
    )?;
    let ivs: Vec<(i64, i64)> = stmt.query_map(params![from, to], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
    })?.collect::<SqlResult<Vec<_>>>()?;
    Ok(merge_intervals(ivs))
}

// ── Queries ───────────────────────────────────────────────────────────────────

pub fn get_screentime(conn: &Connection, from: i64, to: i64) -> SqlResult<ScreentimeResult> {
    let mut stmt = conn.prepare(
        "SELECT s.app, COALESCE(n.display_name, s.app) AS display_name, \
         s.device_id, \
         CAST(SUM(s.usage_seconds) AS INTEGER) AS total \
         FROM screentime s \
         LEFT JOIN app_names n ON s.app = n.bundle_id \
         WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
           AND s.app IS NOT NULL AND s.usage_seconds > 0 \
         GROUP BY s.app, s.device_id"
    )?;

    let mut apps: HashMap<String, AppRow> = HashMap::new();

    let rows = stmt.query_map(params![from, to], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;

    for row in rows {
        let (app, display_name, device_id, total) = row?;
        let entry = apps.entry(app.clone()).or_insert_with(|| AppRow {
            app: app.clone(),
            display_name: display_name.clone(),
            by_device: HashMap::new(),
        });
        entry.display_name = display_name;
        entry.by_device.insert(device_id, total);
    }

    let mut result: Vec<AppRow> = apps.into_values().collect();
    result.sort_by(|a, b| {
        let ta: i64 = a.by_device.values().sum();
        let tb: i64 = b.by_device.values().sum();
        tb.cmp(&ta)
    });
    result.truncate(40);

    let dedup_total = fetch_dedup_total(conn, from, to)?;

    Ok(ScreentimeResult { apps: result, dedup_total })
}

pub fn get_daily(conn: &Connection, from: i64, to: i64) -> SqlResult<DailyResult> {
    let mut stmt = conn.prepare(
        "SELECT DATE(start_time, 'unixepoch', 'localtime') AS day, \
         device_id, \
         CAST(SUM(usage_seconds) AS INTEGER) AS total \
         FROM screentime \
         WHERE start_time >= ?1 AND start_time <= ?2 \
           AND app IS NOT NULL AND usage_seconds > 0 \
         GROUP BY day, device_id \
         ORDER BY day ASC"
    )?;

    let rows: Vec<(String, String, i64)> = stmt.query_map(params![from, to], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    // Fetch raw intervals for dedup computation (one query covers the whole range)
    let mut ivs_by_day = fetch_intervals_by_day(conn, from, to)?;

    // Build contiguous date range
    let mut days: BTreeMap<String, DayRow> = local_date_range(conn, from, to)?
        .into_iter()
        .map(|iso| (iso.clone(), DayRow { date: iso, by_device: HashMap::new(), dedup_total: 0 }))
        .collect();

    for (day, device_id, total) in rows {
        if let Some(entry) = days.get_mut(&day) {
            entry.by_device.insert(device_id, total);
        }
    }

    // Fill dedup_total per day
    for (date, entry) in days.iter_mut() {
        let ivs = ivs_by_day.remove(date).unwrap_or_default();
        entry.dedup_total = merge_intervals(ivs);
    }

    Ok(DailyResult { days: days.into_values().collect() })
}

pub fn get_hourly(conn: &Connection, from: i64, to: i64) -> SqlResult<HourlyResult> {
    let num_days = ((to - from) as f64 / 86400.0).round().max(1.0) as i64;
    let mut stmt = conn.prepare(
        "SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER) AS hour, \
         device_id, \
         CAST(SUM(usage_seconds) AS INTEGER) AS total \
         FROM screentime \
         WHERE start_time >= ?1 AND start_time <= ?2 \
           AND app IS NOT NULL AND usage_seconds > 0 \
         GROUP BY hour, device_id \
         ORDER BY hour ASC"
    )?;

    let rows: Vec<(i64, String, i64)> = stmt.query_map(params![from, to], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    let mut hours: Vec<HourRow> = (0..24).map(|h| HourRow { hour: h, by_device: HashMap::new(), dedup_secs: 0 }).collect();

    for (hour, device_id, total) in rows {
        if let Some(entry) = hours.get_mut(hour as usize) {
            entry.by_device.insert(device_id, total);
        }
    }

    // ── Hourly dedup ──────────────────────────────────────────────────────────
    // For each (local_date, local_hour) bucket, merge overlapping intervals across
    // devices, then average the deduplicated seconds per hour across all days.
    {
        let mut iv_stmt = conn.prepare(
            "SELECT DATE(start_time, 'unixepoch', 'localtime'), \
             CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER), \
             start_time, \
             COALESCE(end_time, start_time + CAST(usage_seconds AS INTEGER)) \
             FROM screentime \
             WHERE start_time >= ?1 AND start_time <= ?2 \
               AND app IS NOT NULL AND usage_seconds > 0"
        )?;

        // bucket: (day_str, hour) → Vec<(start, end)>
        let mut buckets: HashMap<(String, usize), Vec<(i64, i64)>> = HashMap::new();
        let iv_rows = iv_stmt.query_map(params![from, to], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, usize>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?.collect::<SqlResult<Vec<_>>>()?;

        for (day, hour, s, e) in iv_rows {
            buckets.entry((day, hour)).or_default().push((s, e));
        }

        // Accumulate per-hour deduplicated totals across all days, then average
        let mut dedup_sum: [i64; 24] = [0; 24];
        for ((_, hour), ivs) in buckets {
            if hour < 24 {
                dedup_sum[hour] += merge_intervals(ivs);
            }
        }
        for h in 0..24usize {
            hours[h].dedup_secs = dedup_sum[h] / num_days;
        }
    }

    Ok(HourlyResult { hours, num_days })
}

pub fn get_devices(conn: &Connection) -> SqlResult<DevicesResult> {
    let mut stmt = conn.prepare(
        "SELECT s.device_id, \
         CASE \
             WHEN COALESCE(MAX(s.device_model), '') = '' THEN 'mac' \
             WHEN LOWER(MAX(s.device_model)) LIKE 'iphone%' THEN 'iphone' \
             WHEN LOWER(MAX(s.device_model)) LIKE 'ipad%' THEN 'ipad' \
             ELSE 'mac' \
         END AS device_type, \
         COALESCE(MAX(s.device_model), '') AS model, \
         COALESCE(MAX(dn.display_name), '') AS custom_name \
         FROM screentime s \
         LEFT JOIN device_names dn ON s.device_id = dn.device_id \
         WHERE s.usage_seconds > 0 \
         GROUP BY s.device_id"
    )?;

    let mut devices: Vec<DeviceInfo> = stmt.query_map([], |row| {
        let device_id:   String = row.get(0)?;
        let device_type: String = row.get(1)?;
        let model:       String = row.get(2)?;
        let custom_name: String = row.get(3)?;
        let display_name = if !custom_name.is_empty() {
            custom_name
        } else if device_type == "mac" {
            "Mac".to_string()
        } else if !model.is_empty() {
            model
        } else if device_type == "iphone" {
            "iPhone".to_string()
        } else {
            "iPad".to_string()
        };
        Ok(DeviceInfo { device_id, device_type, display_name })
    })?.collect::<SqlResult<Vec<_>>>()?;

    // Sort: mac first, then iphone, then ipad
    devices.sort_by_key(|d| match d.device_type.as_str() {
        "mac"    => 0u8,
        "iphone" => 1,
        _        => 2,
    });

    Ok(DevicesResult { devices })
}

pub fn get_collection_log(conn: &Connection, limit: i64) -> SqlResult<CollectionLogResult> {
    let mut stmt = conn.prepare(
        "SELECT ran_at, records_fetched, records_inserted, \
                COALESCE(mac_fetched,0), COALESCE(mac_inserted,0), \
                COALESCE(biome_fetched,0), COALESCE(biome_inserted,0), \
                error \
         FROM collection_log ORDER BY ran_at DESC LIMIT ?1"
    )?;
    let runs = stmt.query_map(params![limit], |row| {
        Ok(CollectionLogEntry {
            ran_at:         row.get(0)?,
            fetched:        row.get(1)?,
            inserted:       row.get(2)?,
            mac_fetched:    row.get(3)?,
            mac_inserted:   row.get(4)?,
            biome_fetched:  row.get(5)?,
            biome_inserted: row.get(6)?,
            error:          row.get(7)?,
        })
    })?.collect::<SqlResult<Vec<_>>>()?;
    Ok(CollectionLogResult { runs })
}

pub fn update_app_name(conn: &Connection, bundle_id: &str, display_name: &str) -> SqlResult<()> {
    if display_name.trim().is_empty() {
        conn.execute("DELETE FROM app_names WHERE bundle_id = ?1", params![bundle_id])?;
    } else {
        conn.execute(
            "INSERT INTO app_names (bundle_id, display_name) VALUES (?1, ?2) \
             ON CONFLICT(bundle_id) DO UPDATE SET display_name = excluded.display_name",
            params![bundle_id, display_name.trim()],
        )?;
    }
    Ok(())
}

pub fn update_device_name(conn: &Connection, device_id: &str, display_name: &str) -> SqlResult<()> {
    if display_name.trim().is_empty() {
        conn.execute("DELETE FROM device_names WHERE device_id = ?1", params![device_id])?;
    } else {
        conn.execute(
            "INSERT INTO device_names (device_id, display_name) VALUES (?1, ?2) \
             ON CONFLICT(device_id) DO UPDATE SET display_name = excluded.display_name",
            params![device_id, display_name.trim()],
        )?;
    }
    Ok(())
}

pub fn log_collection(
    conn: &Connection,
    ran_at: i64,
    mac_fetched: i64, mac_inserted: i64,
    biome_fetched: i64, biome_inserted: i64,
    error: Option<&str>,
) -> SqlResult<()> {
    conn.execute(
        "INSERT INTO collection_log \
         (ran_at, records_fetched, records_inserted, \
          mac_fetched, mac_inserted, biome_fetched, biome_inserted, error) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            ran_at,
            mac_fetched + biome_fetched,
            mac_inserted + biome_inserted,
            mac_fetched, mac_inserted,
            biome_fetched, biome_inserted,
            error,
        ],
    )?;
    Ok(())
}

#[derive(Serialize, Clone, Default)]
pub struct AppDailyRow {
    pub date:      String,
    pub total:     i64,
    pub by_device: HashMap<String, i64>,
}

#[derive(Serialize)]
pub struct AppDailyResult {
    pub days: Vec<AppDailyRow>,
}

pub fn get_app_daily(conn: &Connection, app_id: &str, from: i64, to: i64) -> SqlResult<AppDailyResult> {
    let mut stmt = conn.prepare(
        "SELECT DATE(start_time, 'unixepoch', 'localtime') AS day, \
         device_id, \
         CAST(SUM(usage_seconds) AS INTEGER) AS total \
         FROM screentime \
         WHERE app = ?1 AND start_time >= ?2 AND start_time <= ?3 \
           AND usage_seconds > 0 \
         GROUP BY day, device_id ORDER BY day ASC"
    )?;

    let mut by_date: BTreeMap<String, AppDailyRow> = BTreeMap::new();
    let rows = stmt.query_map(params![app_id, from, to], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    for (date, device_id, total) in rows {
        let entry = by_date.entry(date.clone()).or_insert_with(|| AppDailyRow {
            date,
            total: 0,
            by_device: HashMap::new(),
        });
        entry.total += total;
        entry.by_device.insert(device_id, total);
    }

    Ok(AppDailyResult { days: by_date.into_values().collect() })
}

// ── Per-app hourly ────────────────────────────────────────────────────────────

#[derive(Serialize, Clone, Default)]
pub struct AppHourRow {
    pub hour:      i64,
    pub total:     i64,
    pub by_device: HashMap<String, i64>,
}

#[derive(Serialize)]
pub struct AppHourlyResult {
    pub hours:    Vec<AppHourRow>,
    pub num_days: i64,
}

pub fn get_app_hourly(conn: &Connection, app_id: &str, from: i64, to: i64) -> SqlResult<AppHourlyResult> {
    let num_days = ((to - from) as f64 / 86400.0).round().max(1.0) as i64;

    let mut stmt = conn.prepare(
        "SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER) AS hour, \
         device_id, \
         CAST(SUM(usage_seconds) AS INTEGER) AS total \
         FROM screentime \
         WHERE app = ?1 AND start_time >= ?2 AND start_time <= ?3 \
           AND usage_seconds > 0 \
         GROUP BY hour, device_id \
         ORDER BY hour ASC"
    )?;

    let mut hours: Vec<AppHourRow> = (0..24)
        .map(|h| AppHourRow { hour: h, total: 0, by_device: HashMap::new() })
        .collect();

    let rows: Vec<(i64, String, i64)> = stmt.query_map(params![app_id, from, to], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    for (hour, device_id, total) in rows {
        if let Some(entry) = hours.get_mut(hour as usize) {
            entry.by_device.insert(device_id.clone(), total);
            entry.total += total;
        }
    }

    Ok(AppHourlyResult { hours, num_days })
}

// ── Category queries ──────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct CategoryTotalRow {
    pub category: String,
    pub total:    i64,
}

#[derive(Serialize)]
pub struct CategoryScreentimeResult {
    pub categories: Vec<CategoryTotalRow>,
}

#[derive(Serialize, Clone, Default)]
pub struct CategoryDayRow {
    pub date:        String,
    pub by_category: HashMap<String, i64>,
}

#[derive(Serialize)]
pub struct CategoryDailyResult {
    pub days: Vec<CategoryDayRow>,
}

#[derive(Serialize, Clone, Default)]
pub struct CategoryHourRow {
    pub hour:        i64,
    pub by_category: HashMap<String, i64>,
}

#[derive(Serialize)]
pub struct CategoryHourlyResult {
    pub hours:    Vec<CategoryHourRow>,
    pub num_days: i64,
}

#[derive(Serialize)]
pub struct AppInCategoryRow {
    pub app:          String,
    pub display_name: String,
    pub total:        i64,
}

#[derive(Serialize)]
pub struct AppsInCategoryResult {
    pub apps:     Vec<AppInCategoryRow>,
    pub category: String,
}

#[derive(Serialize)]
pub struct AppCategoryResult {
    pub category: String,
}

// ── Shared raw-interval helpers for category queries ──────────────────────────

/// Build a dynamic `AND alias.device_id IN (...)` clause for a list of device IDs.
/// Returns the SQL fragment and the bind values to append after the query's fixed
/// parameters. `None` means "all devices"; an empty list matches no rows.
fn device_filter(alias: &str, device_ids: Option<&[String]>, start_idx: usize) -> (String, Vec<Value>) {
    match device_ids {
        None => (String::new(), Vec::new()),
        Some(ids) if ids.is_empty() => (" AND 0".to_string(), Vec::new()),
        Some(ids) => {
            let placeholders = (start_idx..start_idx + ids.len())
                .map(|i| format!("?{}", i))
                .collect::<Vec<_>>()
                .join(",");
            let clause = format!(" AND {}.device_id IN ({})", alias, placeholders);
            let values = ids.iter().map(|id| Value::Text(id.clone())).collect();
            (clause, values)
        }
    }
}

/// One raw row used by all three category dedup paths.
/// Fetched in a single query; each caller uses the fields it needs.
struct CategoryInterval {
    category: String,
    day:      String,   // local "YYYY-MM-DD"
    hour:     i64,      // local 0-23
    start:    i64,
    end:      i64,
}

fn fetch_category_intervals(
    conn: &Connection,
    from: i64,
    to: i64,
    device_ids: Option<&[String]>,
) -> SqlResult<Vec<CategoryInterval>> {
    let (filter, extra) = device_filter("s", device_ids, 3);
    let sql = format!(
        "SELECT COALESCE(ac.category, 'Other'), \
         DATE(s.start_time, 'unixepoch', 'localtime'), \
         CAST(strftime('%H', s.start_time, 'unixepoch', 'localtime') AS INTEGER), \
         s.start_time, \
         COALESCE(s.end_time, s.start_time + CAST(s.usage_seconds AS INTEGER)) \
         FROM screentime s \
         LEFT JOIN app_categories ac ON s.app = ac.app_id \
         WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
           AND s.app IS NOT NULL AND s.usage_seconds > 0{}",
        filter
    );
    let mut values = vec![Value::Integer(from), Value::Integer(to)];
    values.extend(extra);

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values), |row| {
        Ok(CategoryInterval {
            category: row.get(0)?,
            day:      row.get(1)?,
            hour:     row.get(2)?,
            start:    row.get(3)?,
            end:      row.get(4)?,
        })
    })?.collect::<SqlResult<Vec<_>>>();
    rows
}

pub fn get_category_screentime(
    conn: &Connection,
    from: i64,
    to: i64,
    device_ids: Option<&[String]>,
    dedup: bool,
) -> SqlResult<CategoryScreentimeResult> {
    if dedup {
        let raw = fetch_category_intervals(conn, from, to, device_ids)?;
        let mut by_cat: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
        for iv in raw {
            by_cat.entry(iv.category).or_default().push((iv.start, iv.end));
        }
        let mut categories: Vec<CategoryTotalRow> = by_cat.into_iter()
            .map(|(cat, ivs)| CategoryTotalRow { category: cat, total: merge_intervals(ivs) })
            .filter(|c| c.total > 0)
            .collect();
        categories.sort_by(|a, b| b.total.cmp(&a.total));
        return Ok(CategoryScreentimeResult { categories });
    }

    let (filter, extra) = device_filter("s", device_ids, 3);
    let sql = format!(
        "SELECT COALESCE(ac.category, 'Other') AS cat, \
         CAST(SUM(s.usage_seconds) AS INTEGER) AS total \
         FROM screentime s \
         LEFT JOIN app_categories ac ON s.app = ac.app_id \
         WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
           AND s.app IS NOT NULL AND s.usage_seconds > 0{} \
         GROUP BY cat ORDER BY total DESC",
        filter
    );
    let mut values = vec![Value::Integer(from), Value::Integer(to)];
    values.extend(extra);

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<CategoryTotalRow> = stmt.query_map(params_from_iter(values), |row| {
        Ok(CategoryTotalRow { category: row.get(0)?, total: row.get(1)? })
    })?.collect::<SqlResult<Vec<_>>>()?;
    Ok(CategoryScreentimeResult { categories: rows })
}

pub fn get_category_daily(
    conn: &Connection,
    from: i64,
    to: i64,
    device_ids: Option<&[String]>,
    dedup: bool,
) -> SqlResult<CategoryDailyResult> {
    let mut days: BTreeMap<String, CategoryDayRow> = local_date_range(conn, from, to)?
        .into_iter()
        .map(|date| (date.clone(), CategoryDayRow { date, by_category: HashMap::new() }))
        .collect();

    if dedup {
        let raw = fetch_category_intervals(conn, from, to, device_ids)?;
        let mut by_day_cat: BTreeMap<String, HashMap<String, Vec<(i64, i64)>>> = BTreeMap::new();
        for iv in raw {
            by_day_cat.entry(iv.day).or_default().entry(iv.category).or_default().push((iv.start, iv.end));
        }
        for (date, cats) in by_day_cat {
            let entry = days.entry(date.clone()).or_insert_with(|| CategoryDayRow {
                date,
                by_category: HashMap::new(),
            });
            for (cat, ivs) in cats {
                let total = merge_intervals(ivs);
                if total > 0 {
                    *entry.by_category.entry(cat).or_insert(0) += total;
                }
            }
        }
        return Ok(CategoryDailyResult { days: days.into_values().collect() });
    }

    let (filter, extra) = device_filter("s", device_ids, 3);
    let sql = format!(
        "SELECT DATE(s.start_time, 'unixepoch', 'localtime') AS day, \
         COALESCE(ac.category, 'Other') AS cat, \
         CAST(SUM(s.usage_seconds) AS INTEGER) AS total \
         FROM screentime s \
         LEFT JOIN app_categories ac ON s.app = ac.app_id \
         WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
           AND s.app IS NOT NULL AND s.usage_seconds > 0{} \
         GROUP BY day, cat ORDER BY day ASC",
        filter
    );
    let mut values = vec![Value::Integer(from), Value::Integer(to)];
    values.extend(extra);

    let mut stmt = conn.prepare(&sql)?;
    let raw: Vec<(String, String, i64)> = stmt.query_map(params_from_iter(values), |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    for (date, cat, total) in raw {
        if let Some(entry) = days.get_mut(&date) {
            *entry.by_category.entry(cat).or_insert(0) += total;
        }
    }
    Ok(CategoryDailyResult { days: days.into_values().collect() })
}

pub fn get_category_hourly(
    conn: &Connection,
    from: i64,
    to: i64,
    device_ids: Option<&[String]>,
    dedup: bool,
) -> SqlResult<CategoryHourlyResult> {
    let num_days = ((to - from) as f64 / 86400.0).round().max(1.0) as i64;

    let mut hours: Vec<CategoryHourRow> = (0..24)
        .map(|h| CategoryHourRow { hour: h, by_category: HashMap::new() })
        .collect();

    if dedup {
        let raw = fetch_category_intervals(conn, from, to, device_ids)?;
        let mut by_hour_cat: HashMap<i64, HashMap<String, Vec<(i64, i64)>>> = HashMap::new();
        for iv in raw {
            by_hour_cat.entry(iv.hour).or_default().entry(iv.category).or_default().push((iv.start, iv.end));
        }
        for (hour, cats) in by_hour_cat {
            if let Some(entry) = hours.get_mut(hour as usize) {
                for (cat, ivs) in cats {
                    // merge_intervals over the whole range, then average per day
                    entry.by_category.insert(cat, merge_intervals(ivs) / num_days);
                }
            }
        }
        return Ok(CategoryHourlyResult { hours, num_days });
    }

    let (filter, extra) = device_filter("s", device_ids, 3);
    let sql = format!(
        "SELECT CAST(strftime('%H', s.start_time, 'unixepoch', 'localtime') AS INTEGER) AS hour, \
         COALESCE(ac.category, 'Other') AS cat, \
         CAST(SUM(s.usage_seconds) AS INTEGER) AS total \
         FROM screentime s \
         LEFT JOIN app_categories ac ON s.app = ac.app_id \
         WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
           AND s.app IS NOT NULL AND s.usage_seconds > 0{} \
         GROUP BY hour, cat ORDER BY hour ASC",
        filter
    );
    let mut values = vec![Value::Integer(from), Value::Integer(to)];
    values.extend(extra);

    let mut stmt = conn.prepare(&sql)?;
    let raw: Vec<(i64, String, i64)> = stmt.query_map(params_from_iter(values), |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?.collect::<SqlResult<Vec<_>>>()?;

    for (hour, cat, total) in raw {
        if let Some(entry) = hours.get_mut(hour as usize) {
            entry.by_category.insert(cat, total / num_days);
        }
    }
    Ok(CategoryHourlyResult { hours, num_days })
}

pub fn get_apps_in_category(
    conn: &Connection,
    category: &str,
    from: i64,
    to: i64,
    device_ids: Option<&[String]>,
    dedup: bool,
) -> SqlResult<AppsInCategoryResult> {
    let apps: Vec<AppInCategoryRow> = if dedup {
        let (filter, extra) = device_filter("s", device_ids, 4);
        let sql = format!(
            "SELECT s.app, COALESCE(an.display_name, s.app), \
             s.start_time, \
             COALESCE(s.end_time, s.start_time + CAST(s.usage_seconds AS INTEGER)) \
             FROM screentime s \
             LEFT JOIN app_categories ac ON s.app = ac.app_id \
             LEFT JOIN app_names an ON s.app = an.bundle_id \
             WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
               AND s.app IS NOT NULL AND s.usage_seconds > 0 \
               AND COALESCE(ac.category, 'Other') = ?3{}",
            filter
        );
        let mut values = vec![
            Value::Integer(from),
            Value::Integer(to),
            Value::Text(category.to_string()),
        ];
        values.extend(extra);

        let mut stmt = conn.prepare(&sql)?;
        let raw: Vec<(String, String, i64, i64)> = stmt.query_map(params_from_iter(values), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?.collect::<SqlResult<Vec<_>>>()?;

        let mut by_app: HashMap<String, (String, Vec<(i64, i64)>)> = HashMap::new();
        for (app, display_name, start, end) in raw {
            let entry = by_app.entry(app).or_insert_with(|| (display_name, Vec::new()));
            entry.1.push((start, end));
        }
        let mut rows: Vec<AppInCategoryRow> = by_app.into_iter()
            .map(|(app, (display_name, ivs))| AppInCategoryRow {
                app,
                display_name,
                total: merge_intervals(ivs),
            })
            .filter(|r| r.total > 0)
            .collect();
        rows.sort_by(|a, b| b.total.cmp(&a.total));
        rows.truncate(30);
        rows
    } else {
        let (filter, extra) = device_filter("s", device_ids, 4);
        let sql = format!(
            "SELECT s.app, COALESCE(an.display_name, s.app) AS display_name, \
             CAST(SUM(s.usage_seconds) AS INTEGER) AS total \
             FROM screentime s \
             LEFT JOIN app_categories ac ON s.app = ac.app_id \
             LEFT JOIN app_names an ON s.app = an.bundle_id \
             WHERE s.start_time >= ?1 AND s.start_time <= ?2 \
               AND s.app IS NOT NULL AND s.usage_seconds > 0 \
               AND COALESCE(ac.category, 'Other') = ?3{} \
             GROUP BY s.app ORDER BY total DESC LIMIT 30",
            filter
        );
        let mut values = vec![
            Value::Integer(from),
            Value::Integer(to),
            Value::Text(category.to_string()),
        ];
        values.extend(extra);

        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<AppInCategoryRow> = stmt.query_map(params_from_iter(values), |row| {
            Ok(AppInCategoryRow { app: row.get(0)?, display_name: row.get(1)?, total: row.get(2)? })
        })?.collect::<SqlResult<Vec<_>>>()?;
        rows
    };
    Ok(AppsInCategoryResult { apps, category: category.to_string() })
}

pub fn get_app_category(conn: &Connection, app_id: &str) -> SqlResult<AppCategoryResult> {
    let result = conn.query_row(
        "SELECT category FROM app_categories WHERE app_id = ?1",
        params![app_id],
        |row| row.get::<_, String>(0),
    );
    Ok(AppCategoryResult {
        category: result.unwrap_or_else(|_| "Other".to_string()),
    })
}

pub fn set_app_category(conn: &Connection, app_id: &str, category: &str) -> SqlResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO app_categories (app_id, category) VALUES (?1, ?2)",
        params![app_id, category],
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct AllAppCategoryRow {
    pub app_id:       String,
    pub display_name: String,
    pub category:     String,
}

#[derive(Serialize)]
pub struct AllAppCategoriesResult {
    pub apps: Vec<AllAppCategoryRow>,
}

pub fn get_all_app_categories(conn: &Connection) -> SqlResult<AllAppCategoriesResult> {
    let mut stmt = conn.prepare(
        "SELECT s.app, \
         COALESCE(n.display_name, s.app) AS display_name, \
         COALESCE(ac.category, 'Other') AS category \
         FROM (SELECT DISTINCT app FROM screentime WHERE app IS NOT NULL) s \
         LEFT JOIN app_names n ON s.app = n.bundle_id \
         LEFT JOIN app_categories ac ON s.app = ac.app_id \
         ORDER BY display_name ASC"
    )?;
    let apps: Vec<AllAppCategoryRow> = stmt.query_map([], |row| {
        Ok(AllAppCategoryRow {
            app_id:       row.get(0)?,
            display_name: row.get(1)?,
            category:     row.get(2)?,
        })
    })?.collect::<SqlResult<Vec<_>>>()?;
    Ok(AllAppCategoriesResult { apps })
}

// ── Category management ───────────────────────────────────────────────────────

/// The categories seeded by the built-in catalogue. These cannot be removed by the user.
pub const BUILTIN_CATEGORIES: &[&str] = &[
    "Browser", "Communication", "Developer Tools", "Entertainment",
    "Games", "Health & Fitness", "Other", "Productivity", "Social", "Utilities",
];

#[derive(Serialize)]
pub struct CategoriesResult {
    /// All available categories (built-ins + custom), sorted; "Other" always last.
    pub categories: Vec<String>,
    /// Which of those are built-in (cannot be removed).
    pub builtin: Vec<String>,
}

pub fn get_categories(conn: &Connection) -> SqlResult<CategoriesResult> {
    let mut stmt = conn.prepare("SELECT name FROM custom_categories ORDER BY name ASC")?;
    let custom: Vec<String> = stmt.query_map([], |row| row.get(0))?
        .collect::<SqlResult<Vec<_>>>()?;

    let builtin: Vec<String> = BUILTIN_CATEGORIES.iter().map(|s| s.to_string()).collect();
    let mut all: Vec<String> = builtin.clone();
    for c in &custom {
        if !all.contains(c) { all.push(c.clone()); }
    }
    all.sort();
    // Keep "Other" always at the end
    if let Some(pos) = all.iter().position(|s| s == "Other") {
        all.remove(pos);
        all.push("Other".to_string());
    }
    Ok(CategoriesResult { categories: all, builtin })
}

pub fn add_category(conn: &Connection, name: &str) -> SqlResult<()> {
    conn.execute("INSERT OR IGNORE INTO custom_categories (name) VALUES (?1)", params![name])?;
    Ok(())
}

/// Remove a custom category. All apps assigned to it are moved back to "Other".
/// Built-in categories must be validated before calling this (checked in the command layer).
pub fn remove_category(conn: &Connection, name: &str) -> SqlResult<()> {
    conn.execute("UPDATE app_categories SET category = 'Other' WHERE category = ?1", params![name])?;
    conn.execute("DELETE FROM custom_categories WHERE name = ?1", params![name])?;
    Ok(())
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Contiguous local "YYYY-MM-DD" dates from `from` through `min(to, now)`.
/// The frontend passes `from` as local midnight, so we start there directly.
fn local_date_range(conn: &Connection, from: i64, to: i64) -> SqlResult<Vec<String>> {
    let end_ts = to.min(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
    );
    let mut days: BTreeMap<String, ()> = BTreeMap::new();
    let mut cursor = from;
    while cursor <= end_ts {
        days.insert(unix_to_date_local(conn, cursor), ());
        cursor += 86400;
    }
    Ok(days.into_keys().collect())
}

/// Convert a Unix timestamp to a local "YYYY-MM-DD" string using the
/// already-open database connection (avoids pulling in the `chrono` crate
/// and, crucially, avoids opening a fresh in-memory DB on every call).
fn unix_to_date_local(conn: &Connection, ts: i64) -> String {
    conn.query_row(
        "SELECT DATE(?1, 'unixepoch', 'localtime')",
        params![ts],
        |row| row.get(0),
    )
    .unwrap_or_else(|_| {
        // Crude UTC fallback — only reached if SQLite itself is broken.
        let days = ts / 86400;
        let y = 1970 + days / 365;
        format!("{:04}-01-01", y)
    })
}

#[cfg(test)]
mod category_tests {
    use super::*;

    fn local_day_start(conn: &Connection, ts: i64) -> i64 {
        conn.query_row(
            "SELECT CAST(strftime('%s', DATE(?1, 'unixepoch', 'localtime') || ' 00:00:00', 'utc') AS INTEGER)",
            params![ts],
            |row| row.get(0),
        ).unwrap()
    }

    #[test]
    fn category_queries_filter_and_average() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        // Fixed past date: 2025-01-10 (noon UTC) → local midnight.
        let from = local_day_start(&conn, 1_736_510_400);
        let to = from + 2 * 86400;
        let t = from + 9 * 3600;
        let t2 = t + 86400;

        set_app_category(&conn, "app.a", "Social").unwrap();
        set_app_category(&conn, "app.b", "Social").unwrap();

        let insert = |app: &str, start: i64, device: &str| {
            conn.execute(
                "INSERT INTO screentime (app, usage_seconds, start_time, end_time, device_id) \
                 VALUES (?1, 3600, ?2, ?3, ?4)",
                params![app, start, start + 3600, device],
            ).unwrap();
        };
        insert("app.a", t,  "mac");
        insert("app.b", t,  "iphone");
        insert("app.a", t2, "mac");
        insert("app.b", t2, "iphone");

        let mac = vec!["mac".to_string()];
        let iphone = vec!["iphone".to_string()];
        let both = vec!["mac".to_string(), "iphone".to_string()];

        // Device filter (non-dedup): only mac rows.
        let res = get_category_screentime(&conn, from, to, Some(&mac), false).unwrap();
        assert_eq!(res.categories.len(), 1);
        assert_eq!(res.categories[0].total, 7200);

        // Dedup across all devices: overlapping intervals union to 3600/day.
        let res = get_category_screentime(&conn, from, to, None, true).unwrap();
        assert_eq!(res.categories[0].total, 7200);

        // Dedup with an explicit subset of device IDs.
        let res = get_category_screentime(&conn, from, to, Some(&both), true).unwrap();
        assert_eq!(res.categories[0].total, 7200);
        let res = get_category_screentime(&conn, from, to, Some(&iphone), true).unwrap();
        assert_eq!(res.categories[0].total, 7200);

        // Empty device list matches nothing.
        let res = get_category_screentime(&conn, from, to, Some(&[]), false).unwrap();
        assert!(res.categories.is_empty());

        // Hourly is averaged per day: total across hours == 3600 (not 7200).
        let hr = get_category_hourly(&conn, from, to, None, true).unwrap();
        assert_eq!(hr.num_days, 2);
        let sum: i64 = hr.hours.iter().flat_map(|h| h.by_category.values()).sum();
        assert_eq!(sum, 3600);
        let hr = get_category_hourly(&conn, from, to, Some(&mac), false).unwrap();
        let sum: i64 = hr.hours.iter().flat_map(|h| h.by_category.values()).sum();
        assert_eq!(sum, 3600);

        // Daily includes the empty trailing day (3 contiguous days).
        let daily = get_category_daily(&conn, from, to + 3600, None, false).unwrap();
        assert_eq!(daily.days.len(), 3);
        assert!(daily.days[2].by_category.is_empty());
        let daily = get_category_daily(&conn, from, to + 3600, None, true).unwrap();
        assert_eq!(daily.days.len(), 3);

        // Apps in category honours device filter + dedup.
        let apps = get_apps_in_category(&conn, "Social", from, to, Some(&mac), true).unwrap();
        assert_eq!(apps.apps.len(), 1);
        assert_eq!(apps.apps[0].app, "app.a");
        assert_eq!(apps.apps[0].total, 7200);

        let apps = get_apps_in_category(&conn, "Social", from, to, None, true).unwrap();
        assert_eq!(apps.apps.len(), 2);
        assert_eq!(apps.apps[0].total, 7200);
        assert_eq!(apps.apps[1].total, 7200);
    }
}
