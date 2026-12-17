use std::sync::{Arc, Mutex};
use std::time::Duration;
use rusqlite::{Connection, OpenFlags};
use rusqlite::backup::Backup;
use serde::Serialize;
use tauri::{AppHandle, State};
use crate::collect::{check_fda, FdaResult};
use crate::db;
use crate::scheduler;

pub struct DbState(pub Arc<Mutex<Connection>>);
pub struct DbPathState(pub String);

// ── Helpers ───────────────────────────────────────────────────────────────────

fn map_err(e: impl std::fmt::Display) -> String { e.to_string() }

fn validate_ts(from: i64, to: i64) -> Result<(), String> {
    if from < 0 || to < 0 || from > to || to > 9_999_999_999 {
        return Err("Invalid timestamp range".into());
    }
    Ok(())
}

fn today_str() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    if let Ok(mem) = rusqlite::Connection::open_in_memory() {
        let r: Result<String, _> = mem.query_row(
            "SELECT DATE(?1, 'unixepoch', 'localtime')",
            rusqlite::params![secs],
            |row| row.get(0),
        );
        if let Ok(s) = r { return s; }
    }
    "today".to_string()
}

// ── Data queries ──────────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_screentime(from: i64, to: i64, state: State<'_, DbState>) -> Result<db::ScreentimeResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_screentime(&conn, from, to).map_err(map_err)
}

#[tauri::command]
pub fn get_daily(from: i64, to: i64, state: State<'_, DbState>) -> Result<db::DailyResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_daily(&conn, from, to).map_err(map_err)
}

#[tauri::command]
pub fn get_hourly(from: i64, to: i64, state: State<'_, DbState>) -> Result<db::HourlyResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_hourly(&conn, from, to).map_err(map_err)
}

#[tauri::command]
pub fn get_devices(state: State<'_, DbState>) -> Result<db::DevicesResult, String> {
    let conn = state.0.lock().map_err(map_err)?;
    db::get_devices(&conn).map_err(map_err)
}

#[tauri::command]
pub fn get_collection_log(limit: Option<i64>, state: State<'_, DbState>) -> Result<db::CollectionLogResult, String> {
    let safe_limit = limit.unwrap_or(50).clamp(1, 500);
    let conn = state.0.lock().map_err(map_err)?;
    db::get_collection_log(&conn, safe_limit).map_err(map_err)
}

// ── Actions ───────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn trigger_collect(app: AppHandle, state: State<'_, DbState>) -> serde_json::Value {
    if scheduler::is_running() {
        return serde_json::json!({ "ok": false, "error": "Collection already in progress" });
    }
    scheduler::run_collect(&app, state.0.clone());
    serde_json::json!({ "ok": true })
}

#[tauri::command]
pub fn check_fda_cmd() -> FdaResult {
    check_fda()
}

#[tauri::command]
pub async fn open_privacy_settings(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles", None::<&str>)
        .map_err(map_err)
}

#[tauri::command]
pub fn update_app_name(bundle_id: String, name: String, state: State<'_, DbState>) -> Result<(), String> {
    if bundle_id.is_empty() || bundle_id.len() > 512 {
        return Err("Invalid bundleId".into());
    }
    if name.len() > 256 {
        return Err("Name too long".into());
    }
    let conn = state.0.lock().map_err(map_err)?;
    db::update_app_name(&conn, &bundle_id, &name).map_err(map_err)
}

// ── Export / Import ───────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct ExportResult {
    ok: bool,
    path: Option<String>,
    error: Option<String>,
}

fn same_file(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Write a consistent snapshot of `src` to `dest_path` using SQLite's online
/// backup API (safe while the source connection is in WAL mode).
fn backup_to_file(src: &Connection, dest_path: &str) -> Result<(), String> {
    if std::path::Path::new(dest_path).exists() {
        std::fs::remove_file(dest_path).map_err(map_err)?;
    }
    let mut dest = Connection::open(dest_path).map_err(map_err)?;
    let backup = Backup::new(src, &mut dest).map_err(map_err)?;
    backup
        .run_to_completion(5, Duration::from_millis(50), None)
        .map_err(map_err)?;
    Ok(())
}

/// Restore a backup file into the live connection via SQLite's backup API.
fn restore_from_file(dest: &Arc<Mutex<Connection>>, source_path: &str) -> Result<(), String> {
    let src = Connection::open_with_flags(
        source_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ).map_err(map_err)?;

    // Basic sanity check so arbitrary SQLite files can't replace the history.
    let has_screentime: i64 = src
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'screentime'",
            [],
            |row| row.get(0),
        )
        .map_err(map_err)?;
    if has_screentime == 0 {
        return Err("Not a valid Screenlog backup (missing screentime table)".into());
    }

    let mut dest_conn = dest.lock().map_err(map_err)?;
    let backup = Backup::new(&src, &mut dest_conn).map_err(map_err)?;
    backup
        .run_to_completion(5, Duration::from_millis(50), None)
        .map_err(map_err)?;
    Ok(())
}

#[tauri::command]
pub async fn export_db(
    app: AppHandle,
    db_path_state: State<'_, DbPathState>,
    state: State<'_, DbState>,
) -> Result<ExportResult, String> {
    use tauri_plugin_dialog::DialogExt;
    let db_path = db_path_state.0.clone();

    let file = app.dialog()
        .file()
        .set_title("Export Database Backup")
        .set_file_name(&format!("screenlog_backup_{}.db", today_str()))
        .add_filter("SQLite Database", &["db"])
        .blocking_save_file();

    match file {
        Some(dest) => {
            let dest_str = dest.to_string();
            if same_file(&dest_str, &db_path) {
                return Ok(ExportResult {
                    ok: false,
                    path: None,
                    error: Some("Cannot export over the live database file".into()),
                });
            }
            let result = {
                let conn = state.0.lock().map_err(map_err)?;
                backup_to_file(&conn, &dest_str)
            };
            match result {
                Ok(_) => Ok(ExportResult { ok: true, path: Some(dest_str), error: None }),
                Err(e) => Ok(ExportResult { ok: false, path: None, error: Some(e) }),
            }
        }
        None => Ok(ExportResult { ok: false, path: None, error: None }),
    }
}

#[derive(Serialize)]
pub struct ImportResult {
    ok: bool,
    error: Option<String>,
}

#[tauri::command]
pub async fn import_db(
    app: AppHandle,
    db_path_state: State<'_, DbPathState>,
    state: State<'_, DbState>,
) -> Result<ImportResult, String> {
    use tauri_plugin_dialog::DialogExt;
    let db_path = db_path_state.0.clone();

    let file = app.dialog()
        .file()
        .set_title("Import Database Backup")
        .add_filter("SQLite Database", &["db"])
        .blocking_pick_file();

    let source = match file {
        Some(f) => f.to_string(),
        None => return Ok(ImportResult { ok: false, error: None }),
    };

    if same_file(&source, &db_path) {
        return Ok(ImportResult {
            ok: false,
            error: Some("Cannot import the live database file onto itself".into()),
        });
    }

    let confirmed = app.dialog()
        .message("This will completely replace your current history with the data from the backup file. This cannot be undone and the app will restart.")
        .title("Restore backup?")
        .blocking_show();

    if !confirmed {
        return Ok(ImportResult { ok: false, error: None });
    }

    match restore_from_file(&state.0, &source) {
        Ok(_) => {
            app.restart();
            #[allow(unreachable_code)]
            Ok(ImportResult { ok: true, error: None })
        }
        Err(e) => Ok(ImportResult { ok: false, error: Some(e) }),
    }
}

// ── App drill-down ────────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_app_daily(app_id: String, from: i64, to: i64, state: State<'_, DbState>) -> Result<db::AppDailyResult, String> {
    validate_ts(from, to)?;
    if app_id.is_empty() || app_id.len() > 512 {
        return Err("Invalid app_id".into());
    }
    let conn = state.0.lock().map_err(map_err)?;
    db::get_app_daily(&conn, &app_id, from, to).map_err(map_err)
}

#[tauri::command]
pub fn get_app_hourly(app_id: String, from: i64, to: i64, state: State<'_, DbState>) -> Result<db::AppHourlyResult, String> {
    validate_ts(from, to)?;
    if app_id.is_empty() || app_id.len() > 512 {
        return Err("Invalid app_id".into());
    }
    let conn = state.0.lock().map_err(map_err)?;
    db::get_app_hourly(&conn, &app_id, from, to).map_err(map_err)
}

// ── Category queries ──────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_category_screentime(from: i64, to: i64, device_ids: Option<Vec<String>>, dedup: bool, state: State<'_, DbState>) -> Result<db::CategoryScreentimeResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_category_screentime(&conn, from, to, device_ids.as_deref(), dedup).map_err(map_err)
}

#[tauri::command]
pub fn get_category_daily(from: i64, to: i64, device_ids: Option<Vec<String>>, dedup: bool, state: State<'_, DbState>) -> Result<db::CategoryDailyResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_category_daily(&conn, from, to, device_ids.as_deref(), dedup).map_err(map_err)
}

#[tauri::command]
pub fn get_category_hourly(from: i64, to: i64, device_ids: Option<Vec<String>>, dedup: bool, state: State<'_, DbState>) -> Result<db::CategoryHourlyResult, String> {
    validate_ts(from, to)?;
    let conn = state.0.lock().map_err(map_err)?;
    db::get_category_hourly(&conn, from, to, device_ids.as_deref(), dedup).map_err(map_err)
}

#[tauri::command]
pub fn get_apps_in_category(category: String, from: i64, to: i64, device_ids: Option<Vec<String>>, dedup: bool, state: State<'_, DbState>) -> Result<db::AppsInCategoryResult, String> {
    validate_ts(from, to)?;
    if category.is_empty() || category.len() > 64 { return Err("Invalid category".into()); }
    let conn = state.0.lock().map_err(map_err)?;
    db::get_apps_in_category(&conn, &category, from, to, device_ids.as_deref(), dedup).map_err(map_err)
}

#[tauri::command]
pub fn get_app_category(app_id: String, state: State<'_, DbState>) -> Result<db::AppCategoryResult, String> {
    if app_id.is_empty() || app_id.len() > 512 { return Err("Invalid app_id".into()); }
    let conn = state.0.lock().map_err(map_err)?;
    db::get_app_category(&conn, &app_id).map_err(map_err)
}

#[tauri::command]
pub fn get_all_app_categories(state: State<'_, DbState>) -> Result<db::AllAppCategoriesResult, String> {
    let conn = state.0.lock().map_err(map_err)?;
    db::get_all_app_categories(&conn).map_err(map_err)
}

#[tauri::command]
pub fn set_app_category(app_id: String, category: String, state: State<'_, DbState>) -> Result<(), String> {
    if app_id.is_empty() || app_id.len() > 512 { return Err("Invalid app_id".into()); }
    if category.is_empty() || category.len() > 64 { return Err("Invalid category".into()); }
    let conn = state.0.lock().map_err(map_err)?;
    db::set_app_category(&conn, &app_id, &category).map_err(map_err)
}

// ── Category management ───────────────────────────────────────────────────────

#[tauri::command]
pub fn get_categories(state: State<'_, DbState>) -> Result<db::CategoriesResult, String> {
    let conn = state.0.lock().map_err(map_err)?;
    db::get_categories(&conn).map_err(map_err)
}

#[tauri::command]
pub fn add_category(name: String, state: State<'_, DbState>) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.len() > 64 { return Err("Invalid category name".into()); }
    let conn = state.0.lock().map_err(map_err)?;
    db::add_category(&conn, &name).map_err(map_err)
}

#[tauri::command]
pub fn remove_category(name: String, state: State<'_, DbState>) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() { return Err("Invalid category name".into()); }
    if db::BUILTIN_CATEGORIES.contains(&name.as_str()) {
        return Err("Cannot remove a built-in category".into());
    }
    let conn = state.0.lock().map_err(map_err)?;
    db::remove_category(&conn, &name).map_err(map_err)
}

// ── Notifications ─────────────────────────────────────────────────────────────

#[tauri::command]
pub fn show_notification(app: AppHandle, title: String, body: String) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(map_err)
}

// ── Autostart (launch at login) ───────────────────────────────────────────────

#[tauri::command]
pub fn get_autostart(app: AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(map_err)
}

#[tauri::command]
pub fn set_autostart(enabled: bool, app: AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let mgr = app.autolaunch();
    if enabled { mgr.enable().map_err(map_err) } else { mgr.disable().map_err(map_err) }
}

// ── Grafana / PostgreSQL push ─────────────────────────────────────────────────

#[tauri::command]
pub async fn test_grafana_push(
    host: String, port: u16, database: String, user: String, password: String,
) -> Result<crate::push::TestResult, String> {
    let cfg = crate::push::PushConfig { host, port, database, user, password };
    Ok(crate::push::test_connection(&cfg).await)
}

#[tauri::command]
pub async fn push_to_grafana(
    host: String, port: u16, database: String, user: String, password: String,
    state: State<'_, DbState>,
) -> Result<crate::push::PushResult, String> {
    let cfg = crate::push::PushConfig { host, port, database, user, password };
    Ok(crate::push::push_all(&cfg, state.0.clone()).await)
}

// ── Device renaming ───────────────────────────────────────────────────────────

#[tauri::command]
pub fn update_device_name(device_id: String, name: String, state: State<'_, DbState>) -> Result<(), String> {
    if device_id.len() > 512 {
        return Err("Invalid deviceId".into());
    }
    if name.len() > 256 {
        return Err("Name too long".into());
    }
    let conn = state.0.lock().map_err(map_err)?;
    db::update_device_name(&conn, &device_id, &name).map_err(map_err)
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    fn tmp_path(name: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("screenlog_test_{}_{}.db", name, std::process::id()));
        let s = p.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&s);
        s
    }

    #[test]
    fn backup_roundtrip_restores_into_live_wal_connection() {
        let export_path = tmp_path("export");

        // Source database with one row (WAL mode like the real app).
        let src = Connection::open_in_memory().unwrap();
        init_test_schema(&src);
        src.execute("INSERT INTO screentime (app, usage_seconds, start_time, device_id) VALUES ('a', 5, 100, '')", []).unwrap();
        backup_to_file(&src, &export_path).unwrap();

        // Exported snapshot is a valid standalone SQLite DB with the row.
        let snap = Connection::open(&export_path).unwrap();
        let n: i64 = snap.query_row("SELECT COUNT(*) FROM screentime", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        drop(snap);

        // Live WAL connection with different data; restore replaces it.
        let live_path = tmp_path("live");
        let live = Connection::open(&live_path).unwrap();
        live.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        init_test_schema(&live);
        live.execute("INSERT INTO screentime (app, usage_seconds, start_time, device_id) VALUES ('b', 9, 200, '')", []).unwrap();

        let shared = Arc::new(Mutex::new(live));
        restore_from_file(&shared, &export_path).unwrap();

        let conn = shared.lock().unwrap();
        let app: String = conn.query_row("SELECT app FROM screentime", [], |r| r.get(0)).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM screentime", [], |r| r.get(0)).unwrap();
        assert_eq!((app.as_str(), n), ("a", 1));
        drop(conn);

        let _ = std::fs::remove_file(&export_path);
        let _ = std::fs::remove_file(&live_path);
        let _ = std::fs::remove_file(format!("{}-wal", live_path));
        let _ = std::fs::remove_file(format!("{}-shm", live_path));
    }

    fn init_test_schema(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS screentime (
                app TEXT NOT NULL,
                usage_seconds REAL,
                start_time INTEGER NOT NULL,
                end_time INTEGER,
                tz_offset INTEGER,
                device_id TEXT NOT NULL DEFAULT '',
                device_model TEXT,
                PRIMARY KEY (app, start_time, device_id)
            );",
        ).unwrap();
    }
}

// ── Window drag ───────────────────────────────────────────────────────────────

#[tauri::command]
pub fn start_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(map_err)
}

// ── CSV export ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn save_csv(app: AppHandle, filename: String, content: String) -> Result<ExportResult, String> {
    use tauri_plugin_dialog::DialogExt;
    let file = app.dialog()
        .file()
        .set_title("Export as CSV")
        .set_file_name(&filename)
        .add_filter("CSV", &["csv"])
        .blocking_save_file();

    match file {
        Some(dest) => {
            let dest_str = dest.to_string();
            match std::fs::write(&dest_str, content) {
                Ok(_) => Ok(ExportResult { ok: true, path: Some(dest_str), error: None }),
                Err(e) => Ok(ExportResult { ok: false, path: None, error: Some(e.to_string()) }),
            }
        }
        None => Ok(ExportResult { ok: false, path: None, error: None }),
    }
}
