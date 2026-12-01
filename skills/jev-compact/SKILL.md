---
name: jev-compact
description: >-
  Check context token usage and tool bloat, run Jev verbatim anchor scoring
  on the active Antigravity conversation, or search spilled command logs with
  BM25. Use when the user invokes /jev-compact or asks to compact, trim, or
  inspect context bloat.
---

# Jev Compact (`/jev-compact`)

Use the bundled `agy-jev-compact` Rust CLI to inspect context bloat, generate Jev verbatim compaction anchors, or search spilled command logs.

## Workflows

### 1. Check token usage, bloat X-Ray, and cumulative savings
Run:
```bash
agy-jev-compact status "$ANTIGRAVITY_CONVERSATION_ID"
agy-jev-compact xray "$ANTIGRAVITY_CONVERSATION_ID" --top 10
agy-jev-compact stats "$ANTIGRAVITY_CONVERSATION_ID"
```

### 2. Score the conversation with Jev & build verbatim anchors
Run:
```bash
agy-jev-compact compact "$ANTIGRAVITY_CONVERSATION_ID" --anchors-out "<artifact_dir>/jev-anchors.md"
```
Replace `<artifact_dir>` with the active conversation's artifact directory (`~/.gemini/antigravity-cli/brain/$ANTIGRAVITY_CONVERSATION_ID` for CLI, or `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID` for App).

Then tell the user the exact reduction percentage, Jev latency, and the one-line in-place `/compact` command referencing `jev-anchors.md` so their session continues without losing exact paths, errors, or commands.

### 3. Search a spilled command log with BM25
When a large command output was distilled and spilled to `scratch/cmd-logs/step-*.log`, run:
```bash
agy-jev-compact find "<spill_log_path>" "<query>" --top 5
```
This returns the top BM25-ranked verbatim line windows with exact `L<start>-L<end>` coordinates in a few milliseconds.
