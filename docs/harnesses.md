# Multi-Harness Setup & Agent Skill

One binary (`tokencrunch`) supports **Antigravity (`agy`)**, **Claude Code**, **OpenAI Codex**, **Pi (`pi.dev`)**, **Oh-My-Pi (`omp`)**, and any MCP/skill-capable orchestrator (**Orca**, **Grokbot**), plus a shared cross-agent skill in [`.agents/skills/tokencrunch/SKILL.md`](../.agents/skills/tokencrunch/SKILL.md).

## Feature Matrix by Harness

| Capability | Antigravity (`agy`) | Claude Code | OpenAI Codex | Pi & Oh-My-Pi (`omp`) | Orca / Grokbot |
| --- | :---: | :---: | :---: | :---: | :---: |
| Streaming command distiller | `hook` (`PreToolUse`) | `claude-hook` | `codex-hook` | `tool_result` via `distill` | Via child agent hooks or CLI `exec` |
| Proactive `read_file` narrower | `hook` (`PreToolUse`) | `claude-hook` | `codex-hook` | CLI `find` / `crunch_query` | Via child agent hooks |
| Retry-loop breaker | `hook` (`Pre/PostToolUse`) | `claude-hook` | `codex-hook` | `tool_call` guard | Via child agent hooks |
| Live mid-session context pruning | — *(uses `jev-anchors.md`)* | — | — | `context` hook (`prune-context`) | Via child agent (Pi/OMP) |
| Code Mode MCP (`crunch_query`, `code_exec`) | `mcp_config.json` | `claude mcp add` | `codex mcp add` | Native `crunch_query` tool | Stdio MCP `tokencrunch mcp` |
| `xray` + `xray --retune` transcript support | Auto-detected | Auto-detected | Auto-detected | Auto-detected | Via underlying harness logs |

## Setup per Harness

### 1. Google Antigravity (`agy`)
```bash
agy plugin install https://github.com/eyaltoledano/tokencrunch
tokencrunch mode local   # or: tokencrunch setup (for Jev/hybrid)
```
The launcher [`scripts/tokencrunch`](../scripts/tokencrunch) is **crash-safe and fail-open**: if a binary is ever missing or killed (`SIGKILL`), hooks print `{"decision":"allow"}` and exit `0` so no session is ever blocked.

### 2. Claude Code
```bash
cargo install --path /path/to/tokencrunch
claude --plugin-dir /path/to/tokencrunch
claude mcp add tokencrunch -- tokencrunch mcp
```

### 3. OpenAI Codex
```bash
cargo install --path /path/to/tokencrunch
codex mcp add tokencrunch -- tokencrunch mcp
cp codex/hooks.json ~/.codex/hooks.json
```
Or merge [`codex/config.snippet.toml`](../codex/config.snippet.toml) into `~/.codex/config.toml`.

### 4. Pi (`pi.dev`) & Oh-My-Pi (`omp`)
The extension [`pi-extension/tokencrunch.ts`](../pi-extension/tokencrunch.ts) has **zero external npm imports**, so the exact same file works in both Pi and Oh-My-Pi — including live `context` pruning via `tokencrunch prune-context`:
```bash
cargo install --path /path/to/tokencrunch
# Pi:
mkdir -p ~/.pi/agent/extensions && cp pi-extension/tokencrunch.ts ~/.pi/agent/extensions/
# Oh-My-Pi:
mkdir -p ~/.omp/agent/extensions && cp pi-extension/tokencrunch.ts ~/.omp/agent/extensions/
# Inside Pi or OMP: /reload
```

### 5. Orca & Grokbot
- **Orca** orchestrates child agents (Claude Code, Codex, Pi, etc.) in Git worktrees. Because hooks & MCP live in the user's global `~/.claude`, `~/.codex`, `~/.pi`, or `~/.gemini` config, **every Orca worker inherits `tokencrunch` automatically** once installed for its underlying harness — and you can register `tokencrunch mcp` directly as an MCP server for Orca's own coordinator.
- **Grokbot** (and any MCP + `SKILL.md`-compatible agent) works out of the box by registering the stdio MCP server (`tokencrunch mcp`) and installing [`.agents/skills/tokencrunch`](../.agents/skills/tokencrunch/SKILL.md) into `.agents/skills/` (or `~/.agents/skills/`).
