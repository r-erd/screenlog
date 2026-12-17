# 004 — Category drilldown ignores dedup and device filters

**Severity:** Medium
**Area:** Backend (`src-tauri/src/db.rs`, `src-tauri/src/commands.rs`), Renderer (`renderer/app.js`, `renderer/api.js`)

## Problem
`fetchAndRenderCategoryDrilldown` does not pass the dedup flag to
`getCategoryHourly` / `getCategoryDaily`, and `getAppsInCategory` has no device
filter or dedup support at all. The "By App" view always includes all devices.

## Fix
- Pass `categoryDedup()` to the category drilldown queries.
- Add device-list filtering and optional dedup to `get_apps_in_category`.
- Pass the device filter and dedup flag from the drilldown.

## Status
- [x] Fixed
