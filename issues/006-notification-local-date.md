# 006 — Goal notifications use UTC date

**Severity:** Medium
**Area:** Renderer (`renderer/app.js`)

## Problem
`checkGoalNotifications` computes today's date with
`new Date().toISOString().slice(0, 10)`, which is UTC. For non-UTC users the
notification reset and day boundary are wrong around midnight. The rest of the
app already uses `localDateStr()`.

## Fix
- Use `localDateStr()` and construct local midnight / end-of-day timestamps.

## Status
- [x] Fixed
