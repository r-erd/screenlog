# 011 — Version drift across manifests

**Severity:** Low
**Area:** `package.json`, `package-lock.json`, `src-tauri/Cargo.lock`

## Problem
`package.json` is still `1.0.0` while `Cargo.toml` / `tauri.conf.json` are
`1.6.0`. `Cargo.lock` still records the crate at `1.5.0`.

## Fix
- Bump `package.json` (and lockfile root version) to `1.6.0`.
- Update `Cargo.lock` to `1.6.0`.

## Status
- [x] Fixed
