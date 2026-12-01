# tokencrunch Documentation

`tokencrunch` is a single ~2.5 MB Rust binary (`serde`, `serde_json`, `ureq` — zero async runtime, zero regex engine) that stops context bloat at every stage of a coding agent session while never ending your session or touching your clipboard.

## Architecture

```mermaid
flowchart LR
    Agent["Agent Turn\n(Antigravity / Claude / Codex / Pi)"] --> Pre["PreToolUse Hook (~2 ms)"]
    Pre -->|"run_command / Bash"| M1["Move 1: Streaming Distiller\nSpill >= 4 KB verbatim -> return errors, test names, hunk map"]
    Pre -->|"un-ranged read > 300L"| M2["Move 2: Read Narrower\n<1 ms offline symbol fast path -> Jev semantic fallback"]
    Pre -->|"3rd identical fail"| LG["Retry-Loop Breaker\nBlocks spin loop until edit/success"]
    Agent -->|"multi-file search / script"| MCP["Code Mode MCP (0 startup tok)\ncrunch_query & code_exec"]
    Agent --> Post["PostInvocation Monitor (O(1) tail scan)"]
    Post -->|">= 200k tokens"| M3["Move 3: 128B Local + Jev Hybrid\nWrites jev-anchors.md for in-place /compact"]
    M1 -->|"need raw lines"| Find["BM25 + Jev find\n10.6 ms on 5.1 MB log"]
    M3 -->|"numeric features + Jev labels"| Train["xray --retune / train\nAsymmetric loss + class-balance guard"]
```

## Guides

| Guide | What it covers |
| --- | --- |
| [Command Distiller & Log Finder](command-distiller.md) | Streaming distillation, spill files, `exec`, `distill`, BM25 + Jev `find`, custom repo rules |
| [Proactive Read Narrowing](read-narrowing.md) | Offline exact-symbol fast path, disk caching, Jev `noul` semantic scoring, whole-file skip safety |
| [Code Mode MCP](code-mode-mcp.md) | Lazy-loaded `crunch_query` and `code_exec` tools, auto-distilled script output, sandbox behavior |
| [128B Local Scorer & `xray --retune`](local-scorer-and-retune.md) | 16 engineered features, `local`/`hybrid`/`jev` modes, multi-session harvesting, asymmetric false-drop training |
| [200k Verbatim Anchors & Loop Guard](verbatim-anchors.md) | O(1) tail-byte usage monitor, `jev-anchors.md`, in-place `/compact`, retry-loop breaker |
| [Cache-Aware HTTP Proxy](proxy.md) | `tokencrunch proxy` loopback server for live Anthropic/OpenAI pruning |
| [Multi-Harness Setup & Agent Skill](harnesses.md) | `tokencrunch install`, Antigravity, Claude Code, Codex, Pi, Oh-My-Pi, Orca & Grokbot |
