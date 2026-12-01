---
name: tokencrunch
description: >-
  Check context token usage and tool bloat, search spilled command logs with
  BM25+Ettin17M/Jev, manage the local Ettin-17M ONNX reranker, run verbatim
  anchor scoring on the active conversation, or audit and retune local weights
  with xray --retune. Use when the user invokes /tokencrunch or asks to
  compact, trim, inspect context bloat, or tune compaction weights.
---

# TokenCrunch (`/tokencrunch`)

Use `tokencrunch` to inspect context bloat, search spilled logs or multi-file codebases (offline with Ettin-17M ONNX or with Jev), generate verbatim compaction anchors without ending the session, and audit/retune local weights.

## Workflows

### 1. Check token usage, bloat X-Ray, and cumulative savings
```bash
tokencrunch status "$ANTIGRAVITY_CONVERSATION_ID"
tokencrunch xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
tokencrunch stats "$ANTIGRAVITY_CONVERSATION_ID"
```

### 2. Score the conversation & build verbatim anchors
```bash
tokencrunch compact "$ANTIGRAVITY_CONVERSATION_ID" --scorer hybrid --anchors-out "<artifact_dir>/jev-anchors.md"
```
Use `--scorer local` for 100% offline Ettin-17M ONNX scoring (run `tokencrunch model pull` once). Replace `<artifact_dir>` with `~/.gemini/antigravity-cli/brain/$ANTIGRAVITY_CONVERSATION_ID` (CLI) or `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID` (App).

### 3. Search a spilled command log
```bash
tokencrunch find "<spill_log_path>" "<query>" --top 5
```
Uses BM25 + local Ettin-17M automatically when cached (or pass `--jev`). Returns verbatim `L<start>-L<end>` windows in milliseconds.

### 4. Benchmark local ONNX or retune 128B weights
```bash
tokencrunch model bench "$ANTIGRAVITY_CONVERSATION_ID"
tokencrunch xray --retune --all --sessions 8
```
Revert custom 128B weights anytime with `tokencrunch train --reset`.
