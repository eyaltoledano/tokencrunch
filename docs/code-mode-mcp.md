# Code Mode MCP (`jev_query` & `code_exec`)

Traditional coding agents often burn 8–12 sequential tool turns just to locate a symbol across files or inspect a dataset (`find` → `read_file` → `read_file` → `read_file`). Every extra turn re-sends the entire prompt prefix and adds seconds of round-trip latency.

`agy-jev-compact mcp` ships a zero-dependency stdio **JSON-RPC 2.0 MCP server** with two lazy-loaded tools (**0 startup tokens** in Antigravity until invoked):

## 1. `jev_query` — Multi-file BM25 + Jev search

Replaces a chain of `grep` + `read_file` turns with a single targeted call:

- Scans up to **250 source files** (honoring `.gitignore`-style directory skips like `target/`, `node_modules/`, `.git/`).
- Ranks line windows locally with zero-alloc Okapi BM25.
- Optionally reranks the top candidates semantically with **TypeSafe Jev** (`use_jev: true`, default).
- Returns exact `file:L<start>-L<end>` snippets with relevance scores.

**Measured:** **120 ms** across 12 Rust source files (`jev=0.95` on exact target function).

### CLI equivalent
```bash
agy-jev-compact query "where is sandbox binary staged?" --dir src --ext rs --top 5
agy-jev-compact query "retry loop breaker" --dir src --no-jev   # 100% offline BM25
```

## 2. `code_exec` — Local script execution with auto-distillation

Runs a short one-off script (`python3`, `node`, or `sh`) locally to filter logs, aggregate JSON, diff files, or inspect data in one turn instead of streaming raw files through the LLM:

- Supports `runtime`: `"python3"`, `"node"`, or `"sh"`.
- Supports `cwd` and `timeout_secs` (bounded for safety).
- Any output `>= 6 KB` is **automatically distilled** through Move 1 and spilled verbatim to disk so a script can never accidentally blow up the context window.

## Enabling in harnesses

- **Antigravity (`agy`):** Auto-configured via `mcp_config.json` + `rules/code-mode.md` (`trigger: model_decision`).
- **Codex:** `codex mcp add jev-compact -- agy-jev-compact mcp`
- **Claude Code:** `claude mcp add jev-compact -- agy-jev-compact mcp`
- **Pi (`pi.dev`):** Registered automatically as the `jev_query` tool by `pi-extension/agy-jev-compact.ts`.
