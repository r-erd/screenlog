# 003 — Hidden devices leak into category mode

**Severity:** High
**Area:** Backend (`src-tauri/src/db.rs`, `src-tauri/src/commands.rs`), Renderer (`renderer/app.js`, `renderer/api.js`)

## Problem
`categoryDeviceFilter()` only supports "exactly one visible device" or `null`
(all devices). With 3+ devices and one hidden, it passes `null`, so every
category query (and dedup) includes the hidden device.

## Fix
- Replace the single `device_id` filter in category queries with an optional
  list of device IDs (`device_ids`).
- Pass the visible device IDs from the renderer whenever at least one device
  is hidden.
- Allow interval-merging dedup for any selected device subset.

## Status
- [x] Fixed
