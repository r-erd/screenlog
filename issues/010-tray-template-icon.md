# 010 — Tray icon template flag missing

**Severity:** Low
**Area:** Backend (`src-tauri/src/main.rs`)

## Problem
The tray loads `iconTemplate.png` / `iconTemplate@2x.png` but never marks the
image as a macOS template image, so it may not adapt to light/dark menu bars.

## Fix
Call `.icon_as_template(true)` on the macOS tray builder.

## Status
- [x] Fixed
