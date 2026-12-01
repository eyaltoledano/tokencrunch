<div align="center">
  <img src="assets/logo.svg" width="64" height="64" alt="agy-jev-compact" />
  <h1>agy-jev-compact</h1>
  <p><strong>2.5 MB Rust context optimizer, Code Mode MCP, and Jev verbatim compactor for Antigravity (<code>agy</code>), Claude Code, Codex &amp; Pi.</strong></p>
  <p>Stop tool bloat before it enters your context window. Stretch your token quota. Never end your session.</p>
</div>

---

## Features & Measured Performance

All hooks run locally in Rust (**~2 ms** hot path, O(1) as sessions grow) with a crash-safe fail-open launcher, and pair with [TypeSafe Jev](https://typesafe.ai) (`jev-latest`) for verbatim relevance decisions instead of lossy summaries.

| Feature | What it does | Measured result *(Apple M4 Max)* | Deep dive |
| --- | --- | --- | --- |
| **Streaming Command Distiller** | Spills `run_command` / `Bash` logs `>= 4 KB` verbatim to disk; returns errors with exact `L<start>-L<end>` lines, failing test names, `git diff` hunk maps, and grouped `rg`/`grep` hits. | **387.5 KB → 1.9 KB** (**99.5% saved**, ~98.7k tok) in **14.2 ms** | [docs/command-distiller.md](docs/command-distiller.md) |
| **Zero-Alloc BM25 + Jev Log Finder** | Search any spilled log with `find <log> "<query>"` (add `--jev` for semantic rerank). | **10.6 ms** median on a **5.1 MB / 100,000-line** log | [docs/command-distiller.md](docs/command-distiller.md) |
| **Proactive `read_file` Narrower** | Narrows large un-ranged reads (`> 300 lines`) via an offline `<1 ms` symbol fast path or Jev semantic block scoring. Skips whole-file reviews. | **2.32 ms** offline (`1–1000 → 505–575`, **93% saved**) | [docs/read-narrowing.md](docs/read-narrowing.md) |
| **Code Mode MCP (`jev_query`, `code_exec`)** | Lazy-loaded (`0` startup tokens). Replaces 10 sequential file-read turns with 1 multi-file BM25+Jev query or local script. | **120 ms** across 12 Rust files (`jev=0.95`); **2.3–3.3x faster** E2E turns | [docs/code-mode-mcp.md](docs/code-mode-mcp.md) |
| **128B Local Model + `xray --retune`** | Built-in 16-feature Rust scorer handles confident keeps/drops offline (`<1 ms`), sending only ambiguous calls (`0.25–0.75`) to Jev. `xray --retune` audits local vs. Jev and retrains with asymmetric false-drop loss + class-balance guard. | **33 ms** offline (`$0`); cuts Jev API calls **~38–80%** in hybrid mode | [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) |
| **200k-Token Jev Verbatim Anchors** | O(1) tail-byte monitor (~2.4 ms). At 200k tokens, scores tool calls and writes `jev-anchors.md` for in-place `/compact`. | **225 tool calls (1.05M chars) scored in 344 ms** (**96% reduction**) | [docs/verbatim-anchors.md](docs/verbatim-anchors.md) |
| **Retry-Loop Breaker** | Blocks a 3rd identical failing command with zero file edits in between; resets automatically on edit or success. | Prevents 30–50k token spin loops | [docs/verbatim-anchors.md](docs/verbatim-anchors.md) |
| **Multi-Harness X-Ray & Agent Skill** | `xray` ranks heaviest tool calls across **Antigravity, Claude Code, Codex, and Pi** `.jsonl` transcripts. Includes [`.agents/skills/jev-compact`](.agents/skills/jev-compact/SKILL.md). | Auto-detects all 4 formats; zero setup | [docs/harnesses.md](docs/harnesses.md) |

---

## Install

### Antigravity (`agy`)
```bash
agy plugin install https://github.com/eyaltoledano/agy-jev-compact
```
The bundled fail-open launcher verifies the GitHub Release binary (`SHA256SUMS.txt`) on first run or builds locally with `cargo`.

### From source (puts `agy-jev-compact` on `PATH` for all harnesses)
```bash
git clone https://github.com/eyaltoledano/agy-jev-compact
cd agy-jev-compact && cargo install --path .
agy-jev-compact init
```

### Claude Code / Codex / Pi / Agent Skill
- **Claude Code:** `claude --plugin-dir /path/to/agy-jev-compact`
- **Codex:** `codex mcp add jev-compact -- agy-jev-compact mcp` + copy [`codex/hooks.json`](codex/hooks.json) to `~/.codex/hooks.json`
- **Pi (`pi.dev`):** `cp pi-extension/agy-jev-compact.ts ~/.pi/agent/extensions/` then `/reload`
- **Agent Skill:** copy [`.agents/skills/jev-compact`](.agents/skills/jev-compact/SKILL.md) into your workspace or `~/.agents/skills/`

See [docs/harnesses.md](docs/harnesses.md) for full per-harness setup.

---

## API Key & Per-Session Control

Add your TypeSafe key once (only needed for Jev semantic narrowing, `find --jev`, `jev_query`, `xray --retune`, and Jev scoring — command distillation, BM25, local symbol narrowing, loop guard, `xray`, and `--scorer local` all work **100% offline**):

```bash
echo 'TYPESAFE_API_KEY=your_key' > ~/.gemini/config/agy-jev-compact.env
chmod 600 ~/.gemini/config/agy-jev-compact.env
```
Auto-discovers `TYPESAFE_API_KEY` / `JEV_API_KEY` from shell env, workspace `.env`, `~/.typesafe_key`, or `~/.claude/settings.json`.

- **Kill switch (1 session):** `AGY_JEV_DISABLED=1 agy`
- **Dormant globally, opt-in per session:** set `{"optInOnly": true}` in `~/.gemini/config/agy-jev-compact.json`, then run `AGY_JEV_ENABLED=1 agy` or `agy-jev-compact enable <conv-id>`.

---

## CLI Reference

Every subcommand shipped in `agy-jev-compact`:

| Command | Purpose |
| --- | --- |
| `agy-jev-compact init [--api-key KEY] [--no-install]` | Save `TYPESAFE_API_KEY` (`0600`), install the Antigravity plugin, and run `doctor` |
| `agy-jev-compact doctor` | Verify binary, shell, key discovery, scorer weights, session state, and data dir |
| `agy-jev-compact status <conv-id\|path>` | O(1) tail-byte token usage & tool-bloat summary |
| `agy-jev-compact stats [conv-id] [--json]` | Cumulative tokens saved across command distill, read narrow, and anchors |
| `agy-jev-compact xray <conv-id\|path> [--top N] [--format auto\|agy\|claude\|codex\|pi] [--retune] [--force] [--json]` | Rank heaviest tool calls; add `--retune` to audit Local vs. Jev and update 128B weights |
| `agy-jev-compact xray --retune --all [--sessions N] [--force] [--json]` | Harvest recent local `agy`/Claude/Codex/Pi transcripts with Jev & retune local weights |
| `agy-jev-compact compact <conv-id\|path> [--scorer hybrid\|local\|jev] [--anchors-out P] [--goal G] [--json]` | Score tool calls and emit `jev-anchors.md` verbatim anchors |
| `agy-jev-compact train [--force] [--reset]` | Distill logged Jev scores into `~/.gemini/config/agy-jev-compact-weights.json` (guarded by class balance + held-out Brier; `--reset` reverts to built-in 128B defaults) |
| `agy-jev-compact find <spill.log> "<query>" [--top N] [--jev]` | Zero-alloc BM25 (+ optional Jev rerank) search over a spilled log |
| `agy-jev-compact query "<question>" [--dir P] [--ext rs,ts] [--top N] [--no-jev]` | Code Mode multi-file BM25 + Jev search across up to 250 files |
| `agy-jev-compact exec [--spill P] [--min-bytes N] [--conv ID] -- <cmd>` | Execute a shell command and stream-distill bulky output |
| `agy-jev-compact distill [--spill P] [--min-bytes N] [--cmd "..."]` | Distill stdin stream in-place (used by Pi `tool_result` & shell pipes) |
| `agy-jev-compact enable\|disable [conv-id]` | Enable or disable hooks for a single conversation ID |
| `agy-jev-compact mcp` | Start the zero-dep stdio JSON-RPC 2.0 Code Mode MCP server (`jev_query`, `code_exec`) |
| `agy-jev-compact hook` | Antigravity lifecycle hook entrypoint (`PreToolUse`, `PostToolUse`, `PostInvocation`) |
| `agy-jev-compact claude-hook \| codex-hook` | Claude Code & Codex `PreToolUse` / `PostToolUse` hook adapter |
| `agy-jev-compact version \| help` | Print version or CLI usage |

---

## Documentation

- [docs/README.md](docs/README.md) — Architecture & how the 4 optimization layers work together
- [docs/command-distiller.md](docs/command-distiller.md) — Streaming command distiller, spill logs, and BM25 + Jev `find`
- [docs/read-narrowing.md](docs/read-narrowing.md) — Offline symbol fast path & Jev semantic line narrowing
- [docs/code-mode-mcp.md](docs/code-mode-mcp.md) — Lazy-loaded `jev_query` & `code_exec` MCP server
- [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) — 128B local model, hybrid cascade, `xray --retune`, and `train`
- [docs/verbatim-anchors.md](docs/verbatim-anchors.md) — 200k-token monitor, `jev-anchors.md`, and retry-loop breaker
- [docs/harnesses.md](docs/harnesses.md) — Antigravity, Claude Code, Codex, Pi & `.agents/skills/jev-compact`

<details>
<summary>Optional config (<code>~/.gemini/config/agy-jev-compact.json</code> &amp; per-repo <code>.agy-jev-compact.json</code>)</summary>

```json
{
  "optInOnly": false,
  "scorerMode": "hybrid",
  "compactAtTokens": 200000,
  "cmdDistillMinBytes": 4096,
  "readNarrowMinLines": 300,
  "enableLoopGuard": true,
  "loopGuardMaxFailures": 2,
  "errorPatterns": ["CUSTOM_FATAL"],
  "noisePatterns": ["[ninja]"],
  "skipCommands": ["my-json-cli"]
}
```

</details>

---

## License

MIT — inspired by [fast-jev-compaction](https://github.com/tamaratran/fast-jev-compaction).
