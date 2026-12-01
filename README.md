<div align="center">
  <img src="assets/logo.svg" width="64" height="64" alt="agy-jev-compact" />
  <h1>agy-jev-compact</h1>
  <p><strong>2.3 MB Rust context optimizer, Code Mode MCP, and Jev verbatim compactor for Antigravity (<code>agy</code>), Claude Code, Codex &amp; Pi.</strong></p>
  <p>Stop tool bloat before it enters your context window. Stretch your token quota. Never end your session.</p>
</div>

---

## Features & Measured Performance

All hooks run locally in Rust (**~2 ms** hot path, O(1) as sessions grow) and pair with [TypeSafe Jev](https://typesafe.ai) (`jev-latest`) for verbatim relevance decisions instead of lossy summaries.

| Feature | What it does | Measured result *(Apple M4 Max)* |
| --- | --- | --- |
| **Streaming Command Distiller** | Spills `run_command` / `Bash` logs `>= 4 KB` verbatim to disk; returns errors with exact `L<start>-L<end>` lines, failing test names, `git diff` hunk maps, and grouped `rg`/`grep` hits. | **387.5 KB → 1.9 KB** (**99.5% saved**, ~98.7k tokens) in **14.2 ms** |
| **Zero-Alloc BM25 + Jev Log Finder** | Search any spilled log with `find <log> "<query>"` (add `--jev` for semantic rerank). | **10.6 ms** median on a **5.1 MB / 100,000-line** log |
| **Proactive `read_file` Narrower** | Narrows large un-ranged file reads (`> 300 lines`) via an offline `<1 ms` symbol fast path or Jev semantic block scoring. Skips whole-file reviews. | **2.32 ms** offline (`1–1000 → 505–575`, **93% saved**) |
| **Code Mode MCP (`jev_query`, `code_exec`)** | Lazy-loaded (`0` startup tokens). Replaces 10 sequential file-read turns with 1 multi-file BM25+Jev query or local script. | **120 ms** across 12 Rust files (`jev=0.95`); **2.3–3.3x faster** E2E agent turns |
| **128B Local Model + Hybrid Jev Cascade** | Built-in 16-feature Rust scorer handles confident keeps/drops offline (`<1 ms`), sending only ambiguous middle calls (`0.25–0.75`) to Jev. `train` distills logged Jev scores into updated local weights only when held-out Brier improves. | **<1 ms** offline (`$0`); cuts Jev calls **50–80%** in hybrid mode |
| **200k-Token Jev Verbatim Anchors** | O(1) tail-byte monitor (~2.4 ms). At 200k tokens, scores all tool calls (hybrid or offline) and writes `jev-anchors.md` for in-place `/compact`. | **225 tool calls (1.05M chars) scored in 344 ms** (**96% reduction**) |
| **Retry-Loop Breaker** | Blocks a 3rd identical failing command with zero file edits in between; resets automatically on edit or success. | Prevents 30–50k token spin loops |
| **Multi-Harness Context X-Ray** | `xray` ranks heaviest tool calls across **Antigravity, Claude Code, Codex, and Pi** `.jsonl` transcripts. | Auto-detects format; zero setup |

---

## Install

### Antigravity (`agy`)
```bash
agy plugin install https://github.com/eyaltoledano/agy-jev-compact
```
The bundled launcher caches the verified GitHub Release binary (`SHA256SUMS.txt`) on first run, or builds locally with `cargo`.

### From source (puts `agy-jev-compact` on `PATH` for all harnesses)
```bash
git clone https://github.com/eyaltoledano/agy-jev-compact
cd agy-jev-compact && cargo install --path .
agy-jev-compact init
```

### Claude Code / Codex / Pi
- **Claude Code:** `claude --plugin-dir /path/to/agy-jev-compact`
- **Codex:** `codex mcp add jev-compact -- agy-jev-compact mcp` + copy [`codex/hooks.json`](codex/hooks.json) to `~/.codex/hooks.json`
- **Pi (`pi.dev`):** `cp pi-extension/agy-jev-compact.ts ~/.pi/agent/extensions/` then `/reload`

---

## API Key

Add your TypeSafe key once (only needed for Jev semantic narrowing, `find --jev`, `jev_query`, and 200k anchors — the distiller, BM25, local symbol narrower, loop guard, and `xray` all work **100% offline**):

```bash
echo 'TYPESAFE_API_KEY=your_key' > ~/.gemini/config/agy-jev-compact.env
chmod 600 ~/.gemini/config/agy-jev-compact.env
```
Also auto-discovers `TYPESAFE_API_KEY` / `JEV_API_KEY` from your shell env, workspace `.env`, `~/.typesafe_key`, or `~/.claude/settings.json`.

---

## Per-Session Control & Safety

- **Kill switch (1 session):** `AGY_JEV_DISABLED=1 agy`
- **Dormant globally, opt-in per session:** set `{"optInOnly": true}` in `~/.gemini/config/agy-jev-compact.json`, then run:
  - `AGY_JEV_ENABLED=1 agy` *(new session)*, or
  - `agy-jev-compact enable <conversation-id>` *(already-open session)*

---

## CLI

```bash
agy-jev-compact doctor                                     # verify binary, key, shell, config
agy-jev-compact xray <conv-id|transcript.jsonl> [--top 10] # rank heaviest tool calls (agy/claude/codex)
agy-jev-compact stats [conv-id]                            # cumulative tokens saved
agy-jev-compact compact <conv-id> [--scorer hybrid|local|jev] --anchors-out anchors.md
agy-jev-compact train                                      # distill logged Jev scores into 128B local weights
agy-jev-compact find <spill.log> "<query>" [--jev]         # BM25 (+ optional Jev) log search
agy-jev-compact enable|disable <conv-id>                   # toggle hooks for one session
```

<details>
<summary>Optional global config (<code>~/.gemini/config/agy-jev-compact.json</code>) &amp; per-repo rules (<code>.agy-jev-compact.json</code>)</summary>

```json
{
  "optInOnly": false,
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
