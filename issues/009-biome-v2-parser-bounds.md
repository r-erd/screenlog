# 009 — Biome v2 parser has unchecked offset math

**Severity:** Low
**Area:** Backend (`src-tauri/src/biome.rs`)

## Problem
`parse_segb_v2` computes `end_offset - prev_end` unchecked and allocates
`vec![0u8; entry_len]`. Corrupt trailer offsets can underflow or request a huge
allocation. The parser is meant to be defensive against format changes.

## Fix
- Use checked/i64 arithmetic for entry lengths.
- Reject negative/oversized entries before allocating.
- Guard padding arithmetic.

## Status
- [x] Fixed
