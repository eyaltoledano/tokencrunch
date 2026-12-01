---
name: tokencrunch
description: >-
  Use tokencrunch to inspect context bloat (status, xray, stats), search
  spilled logs with BM25 + Ettin-17M/Jev (find), run multi-file Code Mode
  queries (query / crunch_query / code_exec), manage the local Ettin-17M ONNX
  reranker (model pull/status/bench), generate verbatim compaction anchors
  (compact), or audit and retune local weights (xray --retune, train).
---

# TokenCrunch (`tokencrunch`)

Use `tokencrunch` to keep context tight, search large logs or codebases in milliseconds (offline with Ettin-17M ONNX or with Jev), build verbatim compaction anchors without ending the session, and audit/retune local weights.

## Quick Command Guide

| Goal | Command |
| --- | --- |
| Verify setup, API key, & local ONNX model | `tokencrunch doctor` |
| Install/benchmark offline Ettin-17M ONNX | `tokencrunch model pull` / `tokencrunch model bench [conv-id]` |
| Check token usage & bloat X-Ray | `tokencrunch status <conv-id\|path>` and `tokencrunch xray <conv-id\|path> --top 10` |
| Check cumulative savings | `tokencrunch stats [conv-id]` |
| Search a spilled command log | `tokencrunch find "<spill.log>" "<query>" --top 5` *(auto-uses Ettin-17M offline, or add `--jev`)* |
| Multi-file Code Mode search | Prefer MCP `crunch_query` / `code_exec` when loaded, or `tokencrunch query "<question>" --dir . --top 6` |
| Build verbatim anchors before `/compact` | `tokencrunch compact <conv-id\|path> --scorer hybrid --anchors-out "<artifact_dir>/jev-anchors.md"` *(or `--scorer local` offline)* |
| Audit Local vs. Jev & retune 128B weights | `tokencrunch xray <conv-id\|path> --retune` or `tokencrunch xray --retune --all --sessions 8` |
| Train or reset 128B local weights | `tokencrunch train` or `tokencrunch train --reset` |
| Toggle hooks for one session | `tokencrunch enable [conv-id]` / `tokencrunch disable [conv-id]` |

## Workflows

### 1. Inspect Context Bloat & Token Savings
```bash
tokencrunch status "$ANTIGRAVITY_CONVERSATION_ID"
tokencrunch xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
tokencrunch stats "$ANTIGRAVITY_CONVERSATION_ID"
```
Auto-detects Antigravity, Claude Code, Codex, and Pi `.jsonl` transcripts.

### 2. Search a Spilled Command Log Instead of Re-running Commands
When a command output was distilled (`[tokencrunch: ... full log: <path>]`), never re-run the command just to inspect output:
```bash
tokencrunch find "<spill_log_path>" "<error_or_symbol>" --top 5
```
Automatically reranks BM25 windows locally with Ettin-17M when cached (or pass `--jev`). Use `read_file` with exact `StartLine`/`EndLine` from the returned `L<start>-L<end>` range if needed.

### 3. Batch Multi-File Discovery (Code Mode)
- Prefer the `crunch_query` MCP tool (or CLI `tokencrunch query "<question>" --dir src --top 6`; add `--no-jev` for offline Ettin-17M) over 5+ sequential `read_file` calls.
- Prefer `code_exec` for local JSON/CSV/log aggregation (`python3`, `node`, `sh`); outputs `>= 6 KB` are auto-distilled.

### 4. Generate Verbatim Anchors Before `/compact`
```bash
tokencrunch compact "$ANTIGRAVITY_CONVERSATION_ID" \
  --scorer hybrid \
  --anchors-out "<artifact_dir>/jev-anchors.md"
```
Use `--scorer local` for 100% offline Ettin-17M compaction (0 API calls, ~77% reduction). Report reduction %, latency, and give a one-line `/compact` instruction pointing to `jev-anchors.md`.

### 5. Benchmark Local ONNX or Retune 128B Weights
```bash
tokencrunch model pull
tokencrunch model bench "$ANTIGRAVITY_CONVERSATION_ID"
tokencrunch xray --retune --all --sessions 8
```
`train` enforces a class-balance guard (`>= 10` keep & drop) and 2.5× false-drop penalty; revert anytime with `tokencrunch train --reset`.
