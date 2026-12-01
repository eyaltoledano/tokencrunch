---
name: jev-compact
description: >-
  Use agy-jev-compact to inspect context bloat (status, xray, stats), search
  spilled logs with BM25+Jev (find), run multi-file Code Mode queries (query /
  jev_query / code_exec), generate Jev verbatim compaction anchors (compact),
  or audit and retune the 128B local scorer weights (xray --retune, train).
  Use when the user asks to compact, trim, inspect context bloat, search a
  spilled log, or tune compaction weights.
---

# Jev Compact (`agy-jev-compact`)

Use `agy-jev-compact` to keep context tight, search large logs or codebases in milliseconds, build verbatim compaction anchors without ending the session, and retune the built-in 128B local scorer.

## Quick Command Guide

| Goal | Command |
| --- | --- |
| Verify setup, API key, & weights | `agy-jev-compact doctor` |
| Check token usage & bloat X-Ray | `agy-jev-compact status <conv-id\|path>` and `agy-jev-compact xray <conv-id\|path> --top 10` |
| Check cumulative savings | `agy-jev-compact stats [conv-id]` |
| Search a spilled command log (BM25) | `agy-jev-compact find "<spill.log>" "<query>" --top 5` *(add `--jev` for semantic rerank)* |
| Multi-file Code Mode search | Prefer MCP `jev_query` / `code_exec` when loaded, or `agy-jev-compact query "<question>" --dir . --top 6` |
| Build verbatim anchors before `/compact` | `agy-jev-compact compact <conv-id\|path> --scorer hybrid --anchors-out "<artifact_dir>/jev-anchors.md"` |
| Audit Local vs. Jev & retune weights | `agy-jev-compact xray <conv-id\|path> --retune` or `agy-jev-compact xray --retune --all --sessions 8` |
| Train or reset 128B local weights | `agy-jev-compact train` or `agy-jev-compact train --reset` |
| Toggle hooks for one session | `agy-jev-compact enable [conv-id]` / `agy-jev-compact disable [conv-id]` |

## Workflows

### 1. Inspect Context Bloat & Token Savings
When the user asks why context is growing or how much `agy-jev-compact` saved:
```bash
agy-jev-compact status "$ANTIGRAVITY_CONVERSATION_ID"
agy-jev-compact xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
agy-jev-compact stats "$ANTIGRAVITY_CONVERSATION_ID"
```
Works on Antigravity (`$ANTIGRAVITY_CONVERSATION_ID` or `transcript.jsonl`), Claude Code, Codex, and Pi `.jsonl` transcripts (auto-detected).

### 2. Search a Spilled Command Log Instead of Re-running Commands
When a command output was distilled (`[agy-jev-compact: ... full log: <path>]`), never re-run the command just to inspect output. Search the verbatim log directly:
```bash
agy-jev-compact find "<spill_log_path>" "<error_or_symbol>" --top 5
```
Add `--jev` if keyword matching misses semantic phrasing. Use `read_file` with exact `StartLine`/`EndLine` from the returned `L<start>-L<end>` range if you need surrounding context.

### 3. Batch Multi-File Discovery (Code Mode)
When answering a question across several files or analyzing structured output:
- Prefer the `jev_query` MCP tool (or CLI `agy-jev-compact query "<question>" --dir src --top 6`) over 5+ sequential `read_file` calls.
- Prefer `code_exec` for local JSON/CSV/log aggregation (`python3`, `node`, `sh`); outputs `>= 6 KB` are auto-distilled.

### 4. Generate Verbatim Anchors Before `/compact`
```bash
agy-jev-compact compact "$ANTIGRAVITY_CONVERSATION_ID" \
  --scorer hybrid \
  --anchors-out "<artifact_dir>/jev-anchors.md"
```
Use `--scorer local` if offline or no `TYPESAFE_API_KEY` is configured. Report the reduction %, latency, and give the user a one-line `/compact` instruction pointing to `jev-anchors.md` so the session continues in-place.

### 5. Retune the 128B Local Scorer with `xray --retune`
To check where the 128B local scorer disagrees with Jev (false drops vs. false keeps) and update `~/.gemini/config/agy-jev-compact-weights.json`:
```bash
agy-jev-compact xray --retune --all --sessions 8
```
- Uses a **2.5× asymmetric false-drop penalty** and a **class-balance guard** (`>= 10` keep and `>= 10` drop samples for both call and result heads).
- Only overwrites weights if held-out Brier improves without regressing false-drop rate.
- Run `agy-jev-compact train --reset` at any time to revert to built-in 128B defaults.
