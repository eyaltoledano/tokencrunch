# agy-jev-compact

Ultra-fast, 2 MB Rust context bloat reducer, **Jev** verbatim anchor compactor, and Context Bloat X-Ray for **Google Antigravity (`agy`)** — with multi-harness CLI support for **Claude Code** and **Codex** transcripts.

Never ends your session. Never touches your clipboard. Keeps your prompt KV cache lean from turn 1.

## What it does

1. **Streaming `run_command` Output Distiller (`PreToolUse`)**
   - Uses your shell (`zsh` on macOS, `bash`/`sh` elsewhere), preserves exact exit codes (including Unix signals `128+sig`), and spills outputs `>= 4 KB` verbatim to `<artifactDir>/scratch/cmd-logs/step-<N>.log`.
   - Auto-detects `git diff` (file/hunk line map + conflict markers), `rg`/`grep -n` (grouped by file), and build/test runs (verbatim errors with `L<start>-L<end>` coordinates + `── failing tests ──` header + grouped warnings).
   - Zero-dep zero-alloc **Okapi BM25 finder** (`agy-jev-compact find <log> "<query>"`): ~10 ms on a 5 MB / 100k-line log.
   - Custom per-repo rules via `.agy-jev-compact.json` (`errorPatterns`, `noisePatterns`, `skipCommands`, `cmdDistillMinBytes`).

2. **Proactive `read_file` Range Narrowing (`PreToolUse`)**
   - On un-ranged `read_file` calls targeting large files (`> 300 lines`):
     - **<1 ms local symbol fast path** (zero network, works offline) when the prompt names a rare symbol in a tight span.
     - **Jev semantic narrowing** (`noul` scoring over ~60-line structural outlines, cached by `mtime+size`) for conceptual queries.
     - Automatically bypassed on whole-file review prompts (`"entire file"`, `"audit"`, `"line by line"`).

3. **Retry-Loop Breaker (`PreToolUse` + `PostToolUse`)**
   - Stops an agent from burning tokens on 3+ identical failing `run_command` calls in a row with zero file edits in between. Resets automatically after any `edit_file` / `write_file` or a successful run.

4. **200k-Token Jev Verbatim Anchor Compaction (`PostInvocation` + `/jev-compact`)**
   - **O(1) tail-byte monitor (~2.4 ms)**: scans only the tail of `transcript.jsonl`.
   - At `200,000` tokens, runs the exact `fast-jev-compaction` Jev scoring algorithm (`https://api.typesafe.ai/v1/systemone`, `jev-latest`, concurrent `noul` batching, 6-stage state fitter), saves verbatim kept outputs/paths/errors to `<artifactDir>/jev-anchors.md`, and shows a **0-token** inline banner with the in-place `/compact` command.

5. **Code Mode MCP Server (`agy-jev-compact mcp`, lazy-loaded = 0 startup tokens)**
   - **`jev_query`**: BM25 recall across up to 250 files/logs + Jev semantic rerank in **1 tool call** instead of 10 sequential `read_file` turns.
   - **`code_exec`**: runs a short Python/Node/sh script locally so intermediate data stays in script memory and only distilled output enters context.

6. **Context Bloat X-Ray & Savings Stats (`xray`, `stats`, `doctor`, `init`)**
   - `agy-jev-compact xray <conv-id|path>` ranks the heaviest tool calls across **Antigravity, Claude Code, or Codex** transcripts (`--format auto|agy|claude|codex`).

## Quickstart

### From GitHub (Antigravity Plugin)
```bash
agy plugin install https://github.com/<owner>/agy-jev-compact
```

### Local build & one-command setup
```bash
cargo build --release
./target/release/agy-jev-compact init
```

### Per-session control
- **Disable for one session**: `AGY_JEV_DISABLED=1 agy` (or `agy-jev-compact disable "$ANTIGRAVITY_CONVERSATION_ID"`)
- **Dormant globally, opt-in per session**: set `{"optInOnly": true}` in `~/.gemini/config/agy-jev-compact.json`, then either launch with `AGY_JEV_ENABLED=1 agy` or enable an already-open session via `agy-jev-compact enable "$ANTIGRAVITY_CONVERSATION_ID"`.

### Claude Code drop-in plugin
The same repo includes `.claude-plugin/plugin.json` and `claude-hooks/hooks.json` (`Bash` distiller + loop guard + `Read` narrower):
```bash
claude --plugin-dir /path/to/agy-jev-compact
```

## CLI

```bash
agy-jev-compact init [--api-key KEY]
agy-jev-compact doctor
agy-jev-compact xray <conv-id|transcript.jsonl> [--top 10] [--format auto|agy|claude|codex]
agy-jev-compact status <conv-id|transcript.jsonl>
agy-jev-compact stats [conv-id] [--json]
agy-jev-compact compact <conv-id|transcript.jsonl> --anchors-out jev-anchors.md
agy-jev-compact exec --spill /tmp/build.log -- cargo test
agy-jev-compact find /tmp/build.log "error mismatched types" --top 5
```

## Per-repo `.agy-jev-compact.json` (optional)

```json
{
  "cmdDistillMinBytes": 4096,
  "compactAtTokens": 200000,
  "enableLoopGuard": true,
  "loopGuardMaxFailures": 2,
  "errorPatterns": ["METAL_SHADER_ERR", "VALIDATION_FAILED"],
  "noisePatterns": ["[ninja]", "Linking CXX"],
  "skipCommands": ["my-custom-json-tool"]
}
```
