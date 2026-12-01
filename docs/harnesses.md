# Multi-Harness Setup & Agent Skill

One binary (`agy-jev-compact`) supports **Antigravity (`agy`)**, **Claude Code**, **OpenAI Codex**, and **Pi (`pi.dev`)**, plus a shared cross-agent skill in [`.agents/skills/jev-compact/SKILL.md`](../.agents/skills/jev-compact/SKILL.md).

## Feature Matrix by Harness

| Capability | Antigravity (`agy`) | Claude Code | OpenAI Codex | Pi (`pi.dev`) |
| --- | :---: | :---: | :---: | :---: |
| Streaming command distiller | `hook` (`PreToolUse`) | `claude-hook` (`PreToolUse`) | `codex-hook` (`PreToolUse`) | `tool_result` via `distill` |
| Proactive `read_file` narrower | `hook` (`PreToolUse`) | `claude-hook` (`PreToolUse`) | `codex-hook` (`PreToolUse`) | CLI `query` |
| Retry-loop breaker | `hook` (`Pre/PostToolUse`) | `claude-hook` | `codex-hook` | `tool_call` guard |
| Code Mode MCP (`jev_query`, `code_exec`) | `mcp_config.json` | `claude mcp add` | `codex mcp add` | native `jev_query` tool |
| 200k verbatim anchors (`jev-anchors.md`) | `hook` (`PostInvocation`) | CLI `compact` | CLI `compact` | CLI `compact` |
| `xray` + `xray --retune` transcript support | Auto-detected | Auto-detected | Auto-detected | Auto-detected |

## Setup per Harness

### 1. Google Antigravity (`agy`)
```bash
agy plugin install https://github.com/eyaltoledano/agy-jev-compact
agy-jev-compact init
```
The launcher script [`scripts/agy-jev-compact`](../scripts/agy-jev-compact) is **crash-safe and fail-open**: if a binary is ever missing or killed (`SIGKILL`), hooks print `{"decision":"allow"}` and exit `0` so no session is ever blocked.

### 2. Claude Code
```bash
cargo install --path /path/to/agy-jev-compact
claude --plugin-dir /path/to/agy-jev-compact
claude mcp add jev-compact -- agy-jev-compact mcp
```

### 3. OpenAI Codex
```bash
cargo install --path /path/to/agy-jev-compact
codex mcp add jev-compact -- agy-jev-compact mcp
cp codex/hooks.json ~/.codex/hooks.json
```
Or merge [`codex/config.snippet.toml`](../codex/config.snippet.toml) into `~/.codex/config.toml`.

### 4. Pi (`pi.dev`)
```bash
cargo install --path /path/to/agy-jev-compact
mkdir -p ~/.pi/agent/extensions
cp pi-extension/agy-jev-compact.ts ~/.pi/agent/extensions/
# inside Pi: /reload
```

### 5. Cross-Agent Skill (`.agents/skills/jev-compact`)
Copy `.agents/skills/jev-compact/` into any repo's `.agents/skills/` or `~/.agents/skills/` so Antigravity, Claude Code, Codex, and Pi agents know how to invoke `xray`, `xray --retune`, `find`, `query`, `compact`, `stats`, and `train` directly.
