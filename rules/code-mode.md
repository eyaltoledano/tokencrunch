---
trigger: model_decision
description: >-
  Use Code Mode (crunch_query / code_exec) to batch multi-file searches, log analysis,
  or data aggregation into one tool call instead of many sequential read_file turns.
---

When you need to inspect or aggregate across more than 3 files or search large logs:

1. Prefer `crunch_query` (from the `tokencrunch_code-mode` MCP server) to run local BM25 recall + Jev semantic reranking across a directory or file list in a single turn.
2. Prefer `code_exec` (short Python/Node/shell script) when filtering, counting, or cross-referencing data across multiple files so intermediate payloads stay in script memory instead of entering the context window.
