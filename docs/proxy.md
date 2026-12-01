# Cache-Aware Local HTTP Proxy (`tokencrunch proxy`)

Harnesses like **Pi** and **Oh-My-Pi** expose a mutable `context` hook so `tokencrunch` can prune stale reads, edits, and PNGs directly. Other harnesses (**Claude Code**, **Codex**, and any Anthropic/OpenAI-compatible client) don't expose a mutable history hook — `tokencrunch proxy` unlocks the exact same live history pruning for all of them.

## Quickstart

```bash
# Start loopback proxy on 127.0.0.1:4789 (100% offline Ettin-17M pruning, zero external server deps)
tokencrunch proxy --port 4789

# Point Claude Code at it:
ANTHROPIC_BASE_URL=http://127.0.0.1:4789 claude

# Or point Codex / OpenAI-compatible clients at it:
OPENAI_BASE_URL=http://127.0.0.1:4789/v1 codex
```

## How Cache-Aware Hysteresis Works

Naively mutating messages on every turn would bust Anthropic/OpenAI prompt caching and *increase* cost. `tokencrunch proxy` avoids that completely:

1. **Zero-copy pass-through below threshold:** Requests under `--prune-at` (default `80,000` tokens) are forwarded byte-for-byte with `< 1 ms` overhead.
2. **Stepped cache epochs (`--prune-step 30000`):** Once a conversation crosses 80k tokens, `tokencrunch` prunes once and records a watermark — leaving the prefix **100% untouched** for the next ~15–30 turns so prompt caches stay warm!
3. **Strict API safety:** Never orphans a `tool_use` / `tool_result` or `tool_calls` / `tool` pair; always preserves the last `--keep-recent` messages (default `8`) untouched.
4. **Real-time SSE streaming:** Response chunks stream directly back to your client with zero buffering lag.

## What Gets Pruned Live
- **Superseded same-file reads** (`[superseded by later read/edit of <path>]`)
- **Old succeeded `edit` / `write` payloads** collapsed into a 1-line summary
- **Older vision PNGs** aged out (keeps the latest 3 images live)
- **Irrelevant older tool outputs** dropped via offline **Ettin-17M INT8 ONNX**

## Flags

| Flag | Default | Purpose |
| --- | --- | --- |
| `--port <N>` | `4789` | Local bind port (`127.0.0.1`) |
| `--upstream <URL>` | auto (`api.anthropic.com` for `/messages`, `api.openai.com` otherwise) | Explicit upstream API base URL |
| `--prune-at <tokens>` | `80000` | Start pruning only above this payload size |
| `--prune-step <tokens>` | `30000` | Minimum growth before re-pruning (preserves prompt cache) |
| `--keep-recent <N>` | `8` | Tail messages always kept verbatim |
| `--scorer local\|hybrid` | `local` | Offline Ettin-17M (default) or hybrid cascade |
