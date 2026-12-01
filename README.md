<div align="center">
  <img src="assets/logo.svg" width="64" height="64" alt="tokencrunch" />
  <h1>tokencrunch</h1>
  <p><strong>Stop tool bloat before it hits your context window. Stretch your AI coding subscription 2–5× further — 100% offline or with Jev — without ever ending your session.</strong></p>
  <p>Works with <strong>Antigravity (<code>agy</code>)</strong>, <strong>Claude Code</strong>, <strong>Codex</strong>, <strong>Pi / Oh-My-Pi</strong>, and any MCP/skill-capable agent.</p>
</div>

---

## Why It Stretches Your Subscription

Most tools wait until your context window is full and then summarize everything away. **`tokencrunch` prevents ~85–90% of token burn *before* compaction ever triggers:**

1. **Command outputs never flood your prompt** — A 387 KB `cargo test` or build log is spilled verbatim to disk and distilled down to **1.9 KB** (**99.5% cut**, 14 ms, deterministic Rust — zero model calls).
2. **Large file reads narrow automatically** — Un-ranged reads on big files shrink from **1,000 → 70 lines** (**93% cut**, 2.3 ms offline) while leaving whole-file reviews untouched.
3. **Multi-file research takes 1 turn instead of 10** — Lazy-loaded Code Mode MCP (`crunch_query`, `code_exec`) runs BM25 + local Ettin-17M/Jev search in **245 ms** (**2.3–3.3× fewer agent turns**).
4. **Spin loops get stopped cold** — A 3rd identical failing command with zero file edits in between is blocked automatically, saving 30–50k wasted tokens.
5. **Compaction is just the safety net** — If a long thread still reaches 200k tokens (or live mid-session in Pi), our built-in **Ettin-17M INT8 ONNX** cross-encoder cuts **88% of bloat 100% offline** (**96.0% agreement with Jev, 0 false drops, `$0`**) — or **91–96%** with TypeSafe Jev.

---

## Measured Performance *(Apple M4 Max)*

| Layer | What it does | Measured result | Deep dive |
| --- | --- | --- | --- |
| **Streaming Command Distiller** | Spills `run_command`/`Bash` logs `>= 4 KB` verbatim (incl. `BypassSandbox: true`); strips git/Blender `\r` progress spam & passing GTest/CTest noise while keeping failures + metrics (`PSNR`/`ms`). | **387.5 KB → 1.9 KB** (**99.5% saved**, ~98.7k tok) in **14.2 ms** | [docs/command-distiller.md](docs/command-distiller.md) |
| **Zero-Alloc BM25 + Local/Jev Finder** | `find <log\|dir> "<query>"` searches spilled logs or whole folders in milliseconds. | **10.6 ms** on **5.1 MB / 100k-line** log | [docs/command-distiller.md](docs/command-distiller.md) |
| **Proactive `read_file` Narrower** | `<1 ms` offline exact-symbol fast path → Ettin-17M ONNX or Jev semantic block narrowing. | **2.32 ms** offline (`1–1000 → 505–575`, **93% saved**) | [docs/read-narrowing.md](docs/read-narrowing.md) |
| **Code Mode MCP (`crunch_query`, `code_exec`)** | `0` startup tokens; replaces 10 sequential file reads with 1 batched query or local script. | **245 ms offline** (`ettin=0.84`) / **120 ms Jev** across 14 Rust files | [docs/code-mode-mcp.md](docs/code-mode-mcp.md) |
| **Offline Ettin-17M ONNX + Hybrid Jev** | In-process `cross-encoder/ettin-reranker-17m-v1` (INT8, Apache-2.0, ~21 MB cached, zero server) + structural guards. | **96.0% agreement with Jev (`0` false drops)**; **88% offline cut** (`$0`) vs **91%** Jev; **3.68 ms** hook startup | [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) |
| **Live Context Pruning (Pi / Oh-My-Pi)** | Prunes stale/superseded reads, collapses old succeeded `edit`/`write` payloads, and ages out older PNGs (keeps latest 3 live) with valid `toolCallId` pairing. | **960 KB → 619 KB** (**35.5% cut**, 201 results pruned) in **1.48 s** offline | [docs/harnesses.md](docs/harnesses.md) |
| **200k Verbatim Anchors & Loop Guard** | O(1) tail monitor writes `jev-anchors.md` for in-place `/compact`; blocks 3rd identical failing command. | **~2.4 ms** per turn; never ends your session | [docs/verbatim-anchors.md](docs/verbatim-anchors.md) |

---

## Quickstart (TL;DR)

### 1. Install
```bash
# Antigravity (agy) — installs plugin + verified release binary automatically
agy plugin install https://github.com/eyaltoledano/tokencrunch

# Or build on PATH for ALL harnesses (Antigravity, Claude Code, Codex, Pi, Oh-My-Pi, MCP)
git clone https://github.com/eyaltoledano/tokencrunch
cd tokencrunch && cargo install --path .
```
*(Need a tiny ~2.5 MB binary without ONNX Runtime? Add `--no-default-features`.)*

### 2. Pick Your Mode (1 command)

**100% Local / Offline (`$0`, no API key, uses Ettin-17M INT8 ONNX — recommended default):**
```bash
tokencrunch mode local        # sets scorerMode="local" & caches ~21 MB Ettin-17M automatically
```

**Hybrid (Ettin-17M offline + TypeSafe Jev for edge cases) or Jev-only:**
```bash
tokencrunch setup             # saves TYPESAFE_API_KEY (0600) & runs doctor
tokencrunch mode hybrid       # or: tokencrunch mode jev
```
*(Want a self-hosted open Jev-style server like **Laya 421M**, **IVE-4B / Ivonnet-0.8B**, or **Qwen3-Reranker**? Point `"baseUrl"` in `~/.gemini/config/tokencrunch.json` to your local endpoint — see [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md).)*

### 3. Connect Other Harnesses (Optional)

| Harness | How to use |
| --- | --- |
| **Claude Code** | `claude --plugin-dir /path/to/tokencrunch` and `claude mcp add tokencrunch -- tokencrunch mcp` |
| **Codex** | `codex mcp add tokencrunch -- tokencrunch mcp` and `cp codex/hooks.json ~/.codex/hooks.json` |
| **Pi (`pi.dev`)** | `cp pi-extension/tokencrunch.ts ~/.pi/agent/extensions/` then run `/reload` *(gets distill, loop guard, live `context` pruning & `crunch_query`)* |
| **Oh-My-Pi (`omp`)** | `cp pi-extension/tokencrunch.ts ~/.omp/agent/extensions/` then run `/reload` *(same zero-import extension — full distill, loop guard, live `context` pruning & `crunch_query`)* |
| **Orca** | Install for your worker harness above (workers in Git worktrees inherit hooks automatically) + register stdio MCP `tokencrunch mcp` in Orca for coordinator queries |
| **Grokbot** | Register stdio MCP `tokencrunch mcp` and copy [`.agents/skills/tokencrunch`](.agents/skills/tokencrunch/SKILL.md) into `.agents/skills/` (or `~/.agents/skills/`) |

### 4. Verify & Smoke-Test
```bash
tokencrunch doctor                                  # confirm v0.7.0, local_onnx: installed, session_active: true
tokencrunch find src "sandbox" --local --top 2      # test offline BM25 + Ettin-17M search
tokencrunch stats                                   # check cumulative tokens saved after a session
```
> **Handing this repo to an AI agent?** Tell it: *"Install `tokencrunch` from this repo (`cargo install --path .` or `agy plugin install`), run `tokencrunch mode local`, wire up the matching harness row above + `.agents/skills/tokencrunch`, and verify with `tokencrunch doctor`."* Instant off-switch if ever needed: `TOKENCRUNCH_DISABLED=1` or `tokencrunch off <conv-id>`.

---

## Everyday CLI (7 Clean Verbs)

| Command | What it does |
| --- | --- |
| `tokencrunch setup` | Guided setup (API key, plugin install, `doctor`) |
| `tokencrunch mode [local\|hybrid\|jev]` | Show or switch scoring mode (`local` auto-pulls Ettin-17M) |
| `tokencrunch doctor` | Verify binary, mode, local ONNX model, key, and hooks |
| `tokencrunch xray <conv-id\|path> [--retune]` | Rank heaviest tool calls across `agy`/Claude/Codex/Pi; `--retune --all` audits Local vs. Jev |
| `tokencrunch find <log\|dir> "<query>" [--jev]` | Unified search: spilled log OR codebase folder (BM25 + Ettin-17M offline / Jev) |
| `tokencrunch compact <conv-id\|path> [--local\|--hybrid\|--jev] [--anchors-out P]` | Build `jev-anchors.md` verbatim anchors for in-place `/compact` |
| `tokencrunch on \| off [conv-id]` | Enable/disable hooks for one session (`TOKENCRUNCH_DISABLED=1` kill switch) |

<details>
<summary>All advanced &amp; internal plumbing commands + config reference</summary>

| Command | Purpose |
| --- | --- |
| `stats [conv-id] [--json]` | Cumulative tokens saved across all moves |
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

## Documentation

- [docs/README.md](docs/README.md) — Architecture overview
- [docs/command-distiller.md](docs/command-distiller.md) — Streaming distiller, spill logs, & BM25/Ettin-17M `find`
- [docs/read-narrowing.md](docs/read-narrowing.md) — Offline symbol fast path & semantic line narrowing
- [docs/code-mode-mcp.md](docs/code-mode-mcp.md) — Lazy-loaded `crunch_query` & `code_exec` MCP server
- [docs/local-scorer-and-retune.md](docs/local-scorer-and-retune.md) — Ettin-17M ONNX, 128B scorer, self-hosted open models (Laya / IVE / Qwen3), & `xray --retune`
- [docs/verbatim-anchors.md](docs/verbatim-anchors.md) — 200k monitor, `jev-anchors.md`, & retry-loop breaker
- [docs/harnesses.md](docs/harnesses.md) — Antigravity, Claude Code, Codex, Pi, Oh-My-Pi, Orca & Grokbot

---

## License

MIT — inspired by [fast-jev-compaction](https://github.com/tamaratran/fast-jev-compaction).
