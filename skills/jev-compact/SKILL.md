---
name: jev-compact
description: >-
  Check context token usage and tool bloat, search spilled command logs with
  BM25+Jev, run Jev verbatim anchor scoring on the active conversation, or
  audit and retune the 128B local scorer with xray --retune. Use when the user
  invokes /jev-compact or asks to compact, trim, inspect context bloat, or
  tune compaction weights.
---

# Jev Compact (`/jev-compact`)

Use `agy-jev-compact` to inspect context bloat, search spilled logs or multi-file codebases, generate Jev verbatim compaction anchors without ending the session, and retune the 128B local scorer.

## Workflows

### 1. Check token usage, bloat X-Ray, and cumulative savings
```bash
agy-jev-compact status "$ANTIGRAVITY_CONVERSATION_ID"
agy-jev-compact xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
agy-jev-compact stats "$ANTIGRAVITY_CONVERSATION_ID"
```

### 2. Score the conversation & build verbatim anchors
```bash
agy-jev-compact compact "$ANTIGRAVITY_CONVERSATION_ID" --scorer hybrid --anchors-out "<artifact_dir>/jev-anchors.md"
```
Replace `<artifact_dir>` with `~/.gemini/antigravity-cli/brain/$ANTIGRAVITY_CONVERSATION_ID` (CLI) or `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID` (App). Use `--scorer local` if offline. Then share the reduction %, latency, and one-line `/compact` instruction referencing `jev-anchors.md`.

### 3. Search a spilled command log with BM25 (+ optional Jev)
```bash
agy-jev-compact find "<spill_log_path>" "<query>" --top 5
```
Add `--jev` for semantic reranking. Returns verbatim `L<start>-L<end>` windows in milliseconds.

### 4. Audit Local vs. Jev & retune the 128B local scorer
```bash
agy-jev-compact xray --retune --all --sessions 8
```
Harvests recent Antigravity, Claude Code, Codex, and Pi transcripts, audits false drops/keeps, and updates `~/.gemini/config/agy-jev-compact-weights.json` only when class-balance and held-out Brier gates pass. Revert anytime with `agy-jev-compact train --reset`.
