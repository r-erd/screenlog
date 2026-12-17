# 012 — Stale launchd job spams collect.log

**Severity:** Low (local machine config)
**Area:** `~/Library/LaunchAgents/com.screentime-check.collect.plist`

## Problem
A launchd agent from the old Python collector is still loaded and runs
`/Users/robinerd/Documents/screentime-check/collect.py` hourly. The script no
longer exists, so every run exits 2 and appends an error to `collect.log`. The
Rust scheduler now handles collection.

## Fix
- Unload the launch agent with `launchctl bootout`.
- Remove the obsolete plist.
- Optionally clear the stale `collect.log`.

## Status
- [x] Fixed
