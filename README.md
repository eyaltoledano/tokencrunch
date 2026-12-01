<div align="center">
  <img src="assets/logo.svg" width="64" height="64" alt="agy-jev-compact" />
  <h1>agy-jev-compact</h1>
  <p><strong>Rust context optimizer, Code Mode MCP, local Ettin-17M ONNX reranker, and Jev verbatim compactor for Antigravity (<code>agy</code>), Claude Code, Codex &amp; Pi.</strong></p>
  <p>Stop tool bloat before it enters your context window. Works 100% offline or with Jev. Never ends your session.</p>
</div>

---

## Features & Measured Performance

All hooks run locally in Rust (**~3.7 ms** hot path, O(1) as sessions grow) with a crash-safe fail-open launcher, optional **in-process `ettin-reranker-17m-v1` INT8 ONNX** (~21 MB cached on demand, zero server), and [TypeSafe Jev](https://typesafe.ai) (`jev-latest`) or self-hosted open decision models via `baseUrl`.

| Feature | What it does | Measured result *(Apple M4 Max)* | Deep dive |
| --- | --- | --- | --- |
| **Streaming Command Distiller** | Spills `run_command` / `Bash` logs `>= 4 KB` verbatim to disk; returns errors with exact `L<start>-L<end>` lines, failing test names, `git diff` hunk maps, and grouped `rg`/`grep` hits. | **387.5 KB → 1.9 KB** (**99.5% saved**, ~98.7k tok) in **14.2 ms** | [docs/command-distiller.md](docs/command-distiller.md) |
| **Zero-Alloc BM25 + Local/Jev Log Finder** | Search any spilled log with `find <log> "<query>"`; auto-reranks offline with Ettin-17M when installed, or add `--jev`. | **10.6 ms** BM25 on a **5.1 MB / 100,000-line** log | [docs/command-distiller.md](docs/command-distiller.md) |
| **Proactive `read_file` Narrower** | Narrows large un-ranged reads (`> 300 lines`) via `<1 ms` offline symbol fast path → Ettin-17M local ONNX or Jev semantic block scoring. Skips whole-file reviews. | **2.32 ms** offline (`1–1000 → 505–575`, **93% saved**) | [docs/read-narrowing.md](docs/read-narrowing.md) |
| **Code Mode MCP (`jev_query`, `code_exec`)** | Lazy-loaded (`0` startup tokens). Replaces 10 sequential file-read turns with 1 multi-file BM25 + Ettin-17M/Jev query or local script. | **120 ms** (`jev=0.95`) / **245 ms offline** (`ettin=0.84`) across 14 Rust files; **2.3–3.3x faster** E2E turns | [docs/code-mode-mcp.md](docs/code-mode-mcp.md) |
| **Local Ettin-17M ONNX + 128B Hybrid** | Built-in `cross-encoder/ettin-reranker-17m-v1` (INT8 ONNX, Apache-2.0, ModernBERT) fused with structural guards runs **100% offline** in-process, or cascades uncertain calls to Jev. | **94.5% agreement with Jev (0 false drops)**; **77% offline reduction** (`0` API calls, `$0`) in **1.26 s**; **6 ms** / 4 pairs | [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) |
| **200k-Token Verbatim Anchors** | O(1) tail-byte monitor (~2.4 ms). At 200k tokens, scores tool calls (offline or hybrid) and writes `jev-anchors.md` for in-place `/compact`. | **225 calls (1.05M chars) in 344 ms** (Jev, 96% cut) or **77% cut offline** | [docs/verbatim-anchors.md](docs/verbatim-anchors.md) |
| **Retry-Loop Breaker** | Blocks a 3rd identical failing command with zero file edits in between; resets automatically on edit or success. | Prevents 30–50k token spin loops | [docs/verbatim-anchors.md](docs/verbatim-anchors.md) |
| **Multi-Harness X-Ray & Agent Skill** | `xray` ranks heaviest tool calls across **Antigravity, Claude Code, Codex, and Pi** `.jsonl` transcripts; `xray --retune` audits Local vs. Jev. Ships [`.agents/skills/jev-compact`](.agents/skills/jev-compact/SKILL.md). | Auto-detects all 4 formats; zero setup | [docs/harnesses.md](docs/harnesses.md) |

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
agy-jev-compact model pull   # optional: caches 21 MB Ettin-17M INT8 ONNX for 100% offline semantic mode
```
*(Want a tiny ~2.5 MB binary without ONNX Runtime? Build with `cargo install --path . --no-default-features`.)*

### Claude Code / Codex / Pi / Agent Skill
- **Claude Code:** `claude --plugin-dir /path/to/agy-jev-compact`
- **Codex:** `codex mcp add jev-compact -- agy-jev-compact mcp` + copy [`codex/hooks.json`](codex/hooks.json) to `~/.codex/hooks.json`
- **Pi (`pi.dev`):** `cp pi-extension/agy-jev-compact.ts ~/.pi/agent/extensions/` then `/reload`
- **Agent Skill:** copy [`.agents/skills/jev-compact`](.agents/skills/jev-compact/SKILL.md) into your workspace or `~/.agents/skills/`

See [docs/harnesses.md](docs/harnesses.md) for full per-harness setup.

---

## Offline Models, API Key & Per-Session Control

`agy-jev-compact` supports a **3-tier decision ladder** — pick zero-cost offline, self-hosted open weights, or TypeSafe Jev:

1. **100% Offline, In-Process (`$0`, zero server):** Run `agy-jev-compact model pull` to cache `cross-encoder/ettin-reranker-17m-v1` (INT8 ONNX, ~21 MB, Apache-2.0). Powers `--scorer local`, offline `read_file` narrowing, offline `find`, and offline `jev_query`.
2. **TypeSafe Jev API (optional):** Add your key once for hybrid cascade & `xray --retune`:
   ```bash
   echo 'TYPESAFE_API_KEY=your_key' > ~/.gemini/config/agy-jev-compact.env
   chmod 600 ~/.gemini/config/agy-jev-compact.env
   ```
   *(Auto-discovers `TYPESAFE_API_KEY` / `JEV_API_KEY` from env, workspace `.env`, `~/.typesafe_key`, or `~/.claude/settings.json`.)*
3. **Self-Hosted Open Jev-Style Server (optional):** Point `"baseUrl"` (or `AGY_JEV_BASE_URL`) at a local Jev-compatible endpoint running open-weights models like **Laya (421M, Apache-2.0)**, **Ivonnet-0.8B / IVE-4B (Apache-2.0)**, or **Qwen3-Reranker**. See [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md).

**Per-Session Control:**
- **Kill switch (1 session):** `AGY_JEV_DISABLED=1 agy`
- **Dormant globally, opt-in per session:** set `{"optInOnly": true}` in `~/.gemini/config/agy-jev-compact.json`, then run `AGY_JEV_ENABLED=1 agy` or `agy-jev-compact enable <conv-id>`.

---

## CLI Reference

Every subcommand shipped in `agy-jev-compact`:

| Command | Purpose |
| --- | --- |
| `agy-jev-compact init [--api-key KEY] [--no-install]` | Save `TYPESAFE_API_KEY` (`0600`), install the Antigravity plugin, and run `doctor` |
| `agy-jev-compact doctor` | Verify binary, shell, key discovery, local ONNX model, scorer weights, session state, and data dir |
| `agy-jev-compact model status\|pull\|remove\|bench [conv-id]` | Manage cached `ettin-reranker-17m-v1` INT8 ONNX model and benchmark it head-to-head against Jev |
| `agy-jev-compact status <conv-id\|path>` | O(1) tail-byte token usage & tool-bloat summary |
| `agy-jev-compact stats [conv-id] [--json]` | Cumulative tokens saved across command distill, read narrow, and anchors |
| `agy-jev-compact xray <conv-id\|path> [--top N] [--format auto\|agy\|claude\|codex\|pi] [--retune] [--force] [--json]` | Rank heaviest tool calls; add `--retune` to audit Local vs. Jev and update 128B weights |
| `agy-jev-compact xray --retune --all [--sessions N] [--force] [--json]` | Harvest recent local `agy`/Claude/Codex/Pi transcripts with Jev & retune 128B weights |
| `agy-jev-compact compact <conv-id\|path> [--scorer hybrid\|local\|jev] [--anchors-out P] [--goal G] [--json]` | Score tool calls (Ettin-17M offline, hybrid, or Jev) and emit `jev-anchors.md` |
| `agy-jev-compact train [--force] [--reset]` | Distill logged Jev scores into `~/.gemini/config/agy-jev-compact-weights.json` (guarded by class balance + held-out Brier; `--reset` reverts to defaults) |
| `agy-jev-compact find <spill.log> "<query>" [--top N] [--jev]` | Zero-alloc BM25 + Ettin-17M (offline) or `--jev` search over a spilled log |
| `agy-jev-compact query "<question>" [--dir P] [--ext rs,ts] [--top N] [--no-jev]` | Code Mode multi-file BM25 + Jev / Ettin-17M search across up to 250 files |
| `agy-jev-compact exec [--spill P] [--min-bytes N] [--conv ID] -- <cmd>` | Execute a shell command and stream-distill bulky output |
| `agy-jev-compact distill [--spill P] [--min-bytes N] [--cmd "..."]` | Distill stdin stream in-place (used by Pi `tool_result` & shell pipes) |
| `agy-jev-compact enable\|disable [conv-id]` | Enable or disable hooks for a single conversation ID |
| `agy-jev-compact mcp` | Start the stdio JSON-RPC 2.0 Code Mode MCP server (`jev_query`, `code_exec`) |
| `agy-jev-compact hook` | Antigravity lifecycle hook entrypoint (`PreToolUse`, `PostToolUse`, `PostInvocation`) |
| `agy-jev-compact claude-hook \| codex-hook` | Claude Code & Codex `PreToolUse` / `PostToolUse` hook adapter |
| `agy-jev-compact version \| help` | Print version or CLI usage |

---

## Documentation

- [docs/README.md](docs/README.md) — Architecture & how the optimization layers work together
- [docs/command-distiller.md](docs/command-distiller.md) — Streaming command distiller, spill logs, and BM25 + Ettin-17M / Jev `find`
- [docs/read-narrowing.md](docs/read-narrowing.md) — Offline symbol fast path, Ettin-17M ONNX, & Jev semantic line narrowing
- [docs/code-mode-mcp.md](docs/code-mode-mcp.md) — Lazy-loaded `jev_query` & `code_exec` MCP server
- [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) — Local Ettin-17M ONNX, 128B scorer, self-hosted open models (Laya / IVE / Qwen3), and `xray --retune`
- [docs/verbatim-anchors.md](docs/verbatim-anchors.md) — 200k-token monitor, `jev-anchors.md`, and retry-loop breaker
- [docs/harnesses.md](docs/harnesses.md) — Antigravity, Claude Code, Codex, Pi & `.agents/skills/jev-compact`

<details>
<summary>Optional config (<code>~/.gemini/config/agy-jev-compact.json</code> &amp; per-repo <code>.agy-jev-compact.json</code>)</summary>

```json
{
  "optInOnly": false,
  "scorerMode": "hybrid",
  "baseUrl": "https://api.typesafe.ai/v1/systemone",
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
