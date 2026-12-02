<div align="center">
  <img src="https://raw.githubusercontent.com/eyaltoledano/tokencrunch/main/assets/logo.svg" width="64" height="64" alt="tokencrunch" />
  <h1>tokencrunch</h1>
  <p><strong>Stop tool bloat before it hits your context window. Stretch your AI coding subscription 2–5× further — 100% offline or with Jev — without ever ending your session.</strong></p>
  <p>One binary for <strong>Antigravity (<code>agy</code>)</strong>, <strong>Claude Code</strong>, <strong>Codex</strong>, <strong>Pi / Oh-My-Pi</strong>, <strong>Orca</strong>, <strong>Grokbot</strong>, and any Anthropic/OpenAI client via <code>tokencrunch proxy</code>.</p>
</div>

---

## What It Does

Most tools wait until your context window is full and then summarize everything away. **`tokencrunch` prevents ~85–90% of token burn *before* compaction ever triggers:**

- **Spills noisy build/test/git/render logs to disk and distills `387 KB → 1.9 KB`** (sees through `wsl ... bash -c`, distills `cmake`/`ninja`/`ctest`/Godot/prove logs, keeps exact errors + `rc=`/`checks=`/`0x` hashes + metrics, strips `\r` progress bars)
- **Hash-verified repeat-read guard & opt-in read narrowing** (read narrowing is **off by default** and skips edited/small `<2000`-line files so builders cutting exact patch hunks always get the full file)
- **Polling-safe spin-loop guard** (exempts `test -e`/`grep`/`tail`/`ls | grep`/sleep polls, exit-1 not-found checks, changed outputs, and custom regex allowlists; never blocks silently)
- **Searches 100k-line logs or whole repos in milliseconds** (zero-alloc BM25 + local Ettin-17M ONNX)
- **Live context pruning** for Pi / Oh-My-Pi — and Claude Code / Codex via a cache-aware fail-open local proxy (prunes stale reads, collapses old edits & ages out old screenshots)
- **Native Windows + macOS + Linux & safe multi-agent config** (per-subagent `.tokencrunch.json`, atomic hot-install backups, `<200 ms` fail-open hooks, and per-subagent `stats --by-agent` with false-cut tracking)

---

## Measured Performance *(Apple M4 Max)*

| Layer | What it does | Measured result | Deep dive |
| --- | --- | --- | --- |
| **Streaming Command Distiller** | Spills `run_command`/`Bash` logs `>= 4 KB` verbatim (incl. `BypassSandbox: true`); strips git/Blender `\r` progress spam & passing GTest/CTest noise while keeping failures + metrics (`PSNR`/`ms`). | **387.5 KB → 1.9 KB** (**99.5% saved**, ~98.7k tok) in **14.2 ms** | [docs/command-distiller.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/command-distiller.md) |
| **Zero-Alloc BM25 + Local/Jev Finder** | `find <log\|dir> "<query>"` searches spilled logs or whole folders in milliseconds. | **10.6 ms** on **5.1 MB / 100k-line** log; **245 ms** across 14 Rust files offline | [docs/command-distiller.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/command-distiller.md) |
| **Read Narrower + Repeat-Read Guard** | `<1 ms` offline exact-symbol fast path → Ettin-17M/Jev semantic narrowing; deadlock-proof guard stops unchanged duplicate re-reads. | **2.32 ms** offline (`1–1000 → 505–575`, **93% saved**) | [docs/read-narrowing.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/read-narrowing.md) |
| **Offline Ettin-17M ONNX + Hybrid Jev** | In-process `cross-encoder/ettin-reranker-17m-v1` (INT8, Apache-2.0, ~21 MB cached, zero server) + structural guards. | **96.0% agreement with Jev (`0` false drops)**; **88% offline cut** (`$0`) vs **91%** Jev; **3.68 ms** hook startup | [docs/local-scorer-and-retune.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/local-scorer-and-retune.md) |
| **Live Context Pruning (Pi/OMP & `proxy`)** | Prunes superseded reads, collapses old succeeded `edit`/`write` args, ages out older PNGs (keeps latest 3), preserves `toolCallId` pairing & prompt-cache epochs. | **960 KB → 618 KB** (**35.6% cut**, 201 results pruned) in **1.50 s** offline | [docs/proxy.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/proxy.md) |
| **200k Verbatim Anchors & Loop Guard** | O(1) tail monitor writes `jev-anchors.md` (salvaging earlier `PSNR`/benchmark metrics, filtering image stubs); blocks 3rd identical failing command. | **~2.4 ms** per turn; never ends your session | [docs/verbatim-anchors.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/verbatim-anchors.md) |

---

## Quickstart

### 1. Install
```bash
# Homebrew (macOS / Linux)
brew install eyaltoledano/tap/tokencrunch

# Cargo (crates.io)
cargo install tokencrunch

# npm / npx (macOS, Linux & Windows x64)
npm i -g tokencrunch                 # or: npx tokencrunch doctor

# Windows prebuilt zip / exe
# Download tokencrunch-windows-x64.zip from GitHub Releases (see docs/windows-wsl-multiagent.md)

# Antigravity (agy) plugin
agy plugin install https://github.com/eyaltoledano/tokencrunch
```
Prebuilt binaries (macOS arm64/x64, Linux x64/arm64, Windows x64 `.exe` + `.zip`) + `SHA256SUMS.txt` are on [GitHub Releases](https://github.com/eyaltoledano/tokencrunch/releases/latest). *(Need a minimal ~2.5 MB binary without local ONNX? Build with `cargo install tokencrunch --no-default-features`.)*

### 2. Pick mode & auto-wire every harness (2 commands)
```bash
tokencrunch mode local        # 100% offline ($0) — auto-downloads 21 MB Ettin-17M ONNX
# Or start ultra-conservatively on heavy multi-agent setups:
# tokencrunch mode distill-only --project
tokencrunch install           # hot-installs with automatic .bak backups (--scope user|project|local)
```
> **Running Claude Code on Windows 10/11 + WSL2 with 8–12 parallel subagents?** Read the full [Windows + WSL2 + Multi-Agent Guide](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/windows-wsl-multiagent.md) (includes the copy-paste safe `distill-only` config).
*(Want TypeSafe Jev hybrid or Jev-only? Run `tokencrunch setup`, then `tokencrunch mode hybrid` or `tokencrunch mode jev`. Want self-hosted **Laya 421M / IVE-4B / Qwen3-Reranker**? Set `"baseUrl"` in `~/.gemini/config/tokencrunch.json`.)*

### 3. Optional: Cache-Aware Live Proxy (for Claude Code, Codex & any Anthropic/OpenAI client)
```bash
tokencrunch proxy --port 4789
# Then launch your client pointed at loopback:
ANTHROPIC_BASE_URL=http://127.0.0.1:4789 claude
OPENAI_BASE_URL=http://127.0.0.1:4789/v1 codex
```

### 4. Verify & Smoke-Test
```bash
tokencrunch doctor                                  # confirm v1.1.1, local_onnx: installed, session_active: true
tokencrunch find src "sandbox" --local --top 2      # test offline BM25 + Ettin-17M search
tokencrunch stats                                   # cumulative tokens, 200k windows, & estimated $ saved
```
> **Handing this repo to an AI agent?** Tell it: *"Install `tokencrunch` (`cargo install --path .` or `agy plugin install`), run `tokencrunch mode local && tokencrunch install && tokencrunch doctor`."* Instant off-switch: `TOKENCRUNCH_DISABLED=1` or `tokencrunch off <conv-id>`. Clean removal: `tokencrunch uninstall`.

---

## Harness Support

| Harness | Auto-wired by `tokencrunch install` | What it gets |
| --- | --- | --- |
| **Antigravity (`agy`)** | `tokencrunch install agy` | Move 1 distill (incl. `BypassSandbox`), Move 2 narrow, Repeat-Read Guard, Loop Guard, 200k anchors, MCP |
| **Claude Code** | `tokencrunch install claude` | Hooks + MCP; add `tokencrunch proxy` for live history/PNG pruning |
| **OpenAI Codex** | `tokencrunch install codex` | Hooks + MCP; add `tokencrunch proxy` for live history/PNG pruning |
| **Pi (`pi.dev`) & Oh-My-Pi (`omp`)** | `tokencrunch install pi` / `omp` | Distill, Loop Guard, live `context` pruning (reads/edits/PNGs), status badge, `crunch_query` |
| **Orca & Grokbot** | `tokencrunch install skills` + `tokencrunch mcp` | Global `~/.agents/skills/tokencrunch/SKILL.md` + stdio MCP; Orca workers inherit child harness hooks |

---

## CLI

| Command | What it does |
| --- | --- |
| `tokencrunch install [all\|agy\|claude\|codex\|pi\|omp\|skills] [--scope user\|project\|local]` | Atomic hot-install with automatic `.bak` backups (`uninstall` cleanly reverses) |
| `tokencrunch mode [local\|hybrid\|jev\|distill-only] [--project]` | Switch scorer mode or enable the safe `distill-only` preset |
| `tokencrunch setup [--api-key KEY]` | Save `TYPESAFE_API_KEY` (`0600`) & verify with `doctor` |
| `tokencrunch doctor` | Health check (binary, mode, local ONNX model, key, and hooks) |
| `tokencrunch stats [conv-id] [--by-agent] [--json]` | Per-session & per-subagent tokens saved, guard fire counts, & false-cut signals |
| `tokencrunch xray <conv-id\|path> [--retune]` | Rank heaviest tool calls across `agy`/Claude/Codex/Pi; `--retune --all` audits Local vs. Jev |
| `tokencrunch find <log\|dir> "<query>" [--jev]` | Unified search: spilled log OR codebase folder (BM25 + Ettin-17M offline / Jev) |
| `tokencrunch compact <conv-id\|path> [--local\|--hybrid\|--jev] [--anchors-out P]` | Build `jev-anchors.md` verbatim anchors for in-place `/compact` |
| `tokencrunch proxy [--port 4789] [--upstream URL]` | Cache-aware local HTTP loopback proxy for live Anthropic/OpenAI pruning |
| `tokencrunch on \| off [conv-id]` | Enable/disable hooks for one session (`TOKENCRUNCH_DISABLED=1` kill switch) |

<details>
<summary>All advanced &amp; internal plumbing commands + config reference</summary>

| Command | Purpose |
| --- | --- |
| `status <conv-id\|path>` | O(1) tail-byte token count & tool-bloat % |
| `model status\|pull\|remove\|bench [conv-id]` | Manage cached Ettin-17M ONNX model & benchmark vs. Jev |
| `train [--force] [--reset]` | Retrain or reset 128B structural weights (guarded by class balance + held-out Brier) |
| `query "<q>" [--dir P] [--ext rs,ts] [--no-jev]` | Direct alias for multi-file `find <dir> "<q>"` |
| `enable \| disable [conv-id]` | Aliases for `on` / `off` |
| `init [--api-key KEY] [--no-install]` | Alias for `setup` |
| `mcp` | Stdio JSON-RPC 2.0 Code Mode MCP server (`crunch_query`, `code_exec`) |
| `hook \| claude-hook \| codex-hook` | Lifecycle hook adapters for Antigravity, Claude Code, and Codex |
| `exec [--spill P] [--min-bytes N] -- <cmd>` | Run a command and stream-distill bulky output |
| `distill [--spill P] [--min-bytes N]` | Distill stdin stream in-place (Pi `tool_result` & pipes) |
| `prune-context [--scorer local\|hybrid] [--keep-recent N]` | Live JSON context pruner for Pi/Oh-My-Pi `context` hooks |
| `version \| help` | Print version or CLI usage |

Optional config (`~/.gemini/config/tokencrunch.json` or per-repo `.tokencrunch.json`):
```json
{
  "optInOnly": false,
  "scorerMode": "local",
  "baseUrl": "https://api.typesafe.ai/v1/systemone",
  "compactAtTokens": 200000,
  "distillBypassSandbox": true,
  "cmdDistillMinBytes": 4096,
  "enableReadNarrow": false,
  "readNarrowMinLines": 2000,
  "enableRepeatReadGuard": true,
  "repeatReadWindowSteps": 25,
  "enableLoopGuard": true,
  "loopGuardMaxFailures": 2,
  "errorPatterns": ["CUSTOM_FATAL"],
  "noisePatterns": ["[ninja]"],
  "skipCommands": ["my-json-cli"]
}
```
</details>

---

## Documentation

- [docs/README.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/README.md) — Architecture overview
- [docs/command-distiller.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/command-distiller.md) — Streaming distiller, spill logs, & BM25/Ettin-17M `find`
- [docs/read-narrowing.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/read-narrowing.md) — Offline symbol fast path, Repeat-Read Guard, & semantic narrowing
- [docs/code-mode-mcp.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/code-mode-mcp.md) — Lazy-loaded `crunch_query` & `code_exec` MCP server
- [docs/local-scorer-and-retune.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/local-scorer-and-retune.md) — Ettin-17M ONNX, 128B scorer, self-hosted open models (Laya / IVE / Qwen3), & `xray --retune`
- [docs/proxy.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/proxy.md) — Cache-aware local HTTP loopback proxy (`tokencrunch proxy`)
- [docs/verbatim-anchors.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/verbatim-anchors.md) — 200k monitor, `jev-anchors.md`, & retry-loop breaker
- [docs/windows-wsl-multiagent.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/windows-wsl-multiagent.md) — Native Windows 10/11, WSL2, Git Bash, `distill-only`, & 8–12 subagent setup
- [docs/harnesses.md](https://github.com/eyaltoledano/tokencrunch/blob/main/docs/harnesses.md) — Antigravity, Claude Code, Codex, Pi, Oh-My-Pi, Orca & Grokbot

---

## License

MIT — inspired by [fast-jev-compaction](https://github.com/tamaratran/fast-jev-compaction).
