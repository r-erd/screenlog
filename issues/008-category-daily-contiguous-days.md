# 008 — Category daily omits zero-usage days

**Severity:** Medium
**Area:** Backend (`src-tauri/src/db.rs`)

## Problem
`get_category_daily` only returns days that appear in the data, unlike
`get_daily` which fills a contiguous date range. Category daily/monthly charts
skip empty days and the x-axis shifts relative to normal mode.

## Fix
- Extract the contiguous local-date range logic from `get_daily` into a helper.
- Use it in `get_category_daily` for both dedup and non-dedup paths.

## Status
- [x] Fixed
