# 005 — `fmtHours` can render "60m" / "1h 60m"

**Severity:** Medium
**Area:** Renderer (`renderer/app.js`)

## Problem
`fmtHours` splits into hours and minutes first and rounds the minutes
afterwards. E.g. 3599 seconds becomes `h = 0, m = 60` and renders as `60m`
instead of `1h`.

## Fix
Round total minutes first, then derive hours and minutes from that.

## Status
- [x] Fixed
