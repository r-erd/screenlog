# 001 — Category hourly charts show totals but are labelled as averages

**Severity:** High
**Area:** Backend (`src-tauri/src/db.rs`), Renderer (`renderer/app.js`)

## Problem
`db::get_category_hourly` returns raw sums over the whole date range and
`CategoryHourlyResult` has no `num_days` field. Normal hourly mode divides by
`num_days`, but category mode (Hourly tab and category drilldown) displays the
totals as "avg" in tooltips and peak values, so values are off by roughly the
number of days in the period.

## Fix
- Add `num_days` to `CategoryHourlyResult` and compute it like `get_hourly`.
- Divide per-hour category values by `num_days` in both the dedup and
  non-dedup paths.
- Read `num_days` in the frontend where needed.

## Status
- [x] Fixed
