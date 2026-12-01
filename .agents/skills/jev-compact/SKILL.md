---
name: jev-compact
description: >-
  Use agy-jev-compact to inspect context bloat (status, xray, stats), search
  spilled logs with BM25 + Ettin-17M/Jev (find), run multi-file Code Mode
  queries (query / jev_query / code_exec), manage the local Ettin-17M ONNX
  reranker (model pull/status/bench), generate verbatim compaction anchors
  (compact), or audit and retune local weights (xray --retune, train).
---

# Jev Compact (`agy-jev-compact`)

Use `agy-jev-compact` to keep context tight, search large logs or codebases in milliseconds (offline with Ettin-17M ONNX or with Jev), build verbatim compaction anchors without ending the session, and audit/retune local weights.

## Quick Command Guide

| Goal | Command |
| --- | --- |
| Verify setup, API key, & local ONNX model | `agy-jev-compact doctor` |
| Install/benchmark offline Ettin-17M ONNX | `agy-jev-compact model pull` / `agy-jev-compact model bench [conv-id]` |
| Check token usage & bloat X-Ray | `agy-jev-compact status <conv-id\|path>` and `agy-jev-compact xray <conv-id\|path> --top 10` |
| Check cumulative savings | `agy-jev-compact stats [conv-id]` |
| Search a spilled command log | `agy-jev-compact find "<spill.log>" "<query>" --top 5` *(auto-uses Ettin-17M offline, or add `--jev`)* |
| Multi-file Code Mode search | Prefer MCP `jev_query` / `code_exec` when loaded, or `agy-jev-compact query "<question>" --dir . --top 6` |
| Build verbatim anchors before `/compact` | `agy-jev-compact compact <conv-id\|path> --scorer hybrid --anchors-out "<artifact_dir>/jev-anchors.md"` *(or `--scorer local` offline)* |
| Audit Local vs. Jev & retune 128B weights | `agy-jev-compact xray <conv-id\|path> --retune` or `agy-jev-compact xray --retune --all --sessions 8` |
| Train or reset 128B local weights | `agy-jev-compact train` or `agy-jev-compact train --reset` |
| Toggle hooks for one session | `agy-jev-compact enable [conv-id]` / `agy-jev-compact disable [conv-id]` |

## Workflows

### 1. Inspect Context Bloat & Token Savings
```bash
agy-jev-compact status "$ANTIGRAVITY_CONVERSATION_ID"
agy-jev-compact xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
agy-jev-compact stats "$ANTIGRAVITY_CONVERSATION_ID"
```
Auto-detects Antigravity, Claude Code, Codex, and Pi `.jsonl` transcripts.

### 2. Search a Spilled Command Log Instead of Re-running Commands
When a command output was distilled (`[agy-jev-compact: ... full log: <path>]`), never re-run the command just to inspect output:
```bash
agy-jev-compact find "<spill_log_path>" "<error_or_symbol>" --top 5
```
Automatically reranks BM25 windows locally with Ettin-17M when cached (or pass `--jev`). Use `read_file` with exact `StartLine`/`EndLine` from the returned `L<start>-L<end>` range if needed.

### 3. Batch Multi-File Discovery (Code Mode)
- Prefer the `jev_query` MCP tool (or CLI `agy-jev-compact query "<question>" --dir src --top 6`; add `--no-jev` for offline Ettin-17M) over 5+ sequential `read_file` calls.
- Prefer `code_exec` for local JSON/CSV/log aggregation (`python3`, `node`, `sh`); outputs `>= 6 KB` are auto-distilled.

### 4. Generate Verbatim Anchors Before `/compact`
```bash
agy-jev-compact compact "$ANTIGRAVITY_CONVERSATION_ID" \
  --scorer hybrid \
  --anchors-out "<artifact_dir>/jev-anchors.md"
```
Use `--scorer local` for 100% offline Ettin-17M compaction (0 API calls, ~77% reduction). Report reduction %, latency, and give a one-line `/compact` instruction pointing to `jev-anchors.md`.

### 5. Benchmark Local ONNX or Retune 128B Weights
```bash
agy-jev-compact model pull
agy-jev-compact model bench "$ANTIGRAVITY_CONVERSATION_ID"
agy-jev-compact xray --retune --all --sessions 8
```
`train` enforces a class-balance guard (`>= 10` keep & drop) and 2.5× false-drop penalty; revert anytime with `agy-jev-compact train --reset`.
