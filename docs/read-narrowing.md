# Move 2: Proactive `read_file` Narrowing

When an agent calls `read_file` / `Read` without line bounds on a large file (`> 300 lines` by default), dumping 1,500 lines into context burns thousands of tokens — most of which are unrelated to the current question.

`agy-jev-compact` proactively rewrites the `PreToolUse` arguments to include targeted `StartLine` / `EndLine` bounds before the file is ever read.

## Three-tier narrowing pipeline

1. **Safety bypass (0 ms):** Immediately skips narrowing when:
   - The caller already provided `StartLine` / `EndLine` (or `offset` / `limit`).
   - The file is `<= readNarrowMinLines` (default `300` lines).
   - The recent user prompt implies a whole-file task (`"review the whole file"`, `"audit"`, `"summarize"`, `"refactor all"`, `"read entire"`).
2. **Tier 1 — Offline exact-symbol fast path (`< 1 ms`, `$0`):**
   - Extracts candidate identifiers (camelCase, snake_case, `foo::bar`, backticked symbols, error lines) from the recent user prompt.
   - Scans the file locally for matching declarations or call sites and returns a tight line window around the match.
   - Measured: **2.32 ms** end-to-end (`1–1000 → 505–575`, **93% tokens saved**) with zero network calls.
3. **Tier 2 — Cached or live Jev semantic block scoring:**
   - Splits the file into logical blocks and checks an `(mtime, file_size, goal_hash)` disk cache first.
   - On cache miss (and when `TYPESAFE_API_KEY` is present), asks Jev (`noul` endpoint) which blocks matter for the active user prompt and narrows `StartLine` / `EndLine` to the top-scoring window.
   - If Jev is unavailable or returns low confidence, fails open and allows the original read untouched.

## Configuration

In `~/.gemini/config/agy-jev-compact.json` or `.agy-jev-compact.json`:

```json
{
  "enableReadNarrow": true,
  "readNarrowMinLines": 300
}
```
