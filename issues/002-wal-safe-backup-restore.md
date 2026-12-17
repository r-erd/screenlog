# 002 — Database export/import is not WAL-safe

**Severity:** High
**Area:** Backend (`src-tauri/src/commands.rs`, `src-tauri/Cargo.toml`)

## Problem
`export_db` and `import_db` use `std::fs::copy` on the main SQLite file while
the app runs in WAL mode with an open connection. Exports can miss data still
in `-wal`; imports can be overwritten by a stale `-wal`/`-shm` replay after
restart or corrupt the live database.

## Fix
- Use the SQLite backup API (enable rusqlite's `backup` feature) to copy from
  the live connection to the destination file on export.
- On import, validate that the source looks like a Screenlog database and use
  the backup API to restore into the live connection, then restart.
- Reject importing the live database file onto itself.

## Status
- [x] Fixed
