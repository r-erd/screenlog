# 007 — Postgres connection string built by interpolation

**Severity:** Medium
**Area:** Backend (`src-tauri/src/push.rs`)

## Problem
`make_client` formats `host`, `database`, `user` and `password` directly into
a libpq connection string. Passwords or names containing spaces, quotes or `=`
break the connection or can inject libpq options.

## Fix
Use `tokio_postgres::Config` with its builder methods instead of string
formatting.

## Status
- [x] Fixed
