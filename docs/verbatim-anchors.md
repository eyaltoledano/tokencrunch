# Move 3: 200k Verbatim Anchors & Retry-Loop Breaker

## O(1) 200k-token monitor & `jev-anchors.md`

Unlike tools that terminate your session or silently overwrite your clipboard, `agy-jev-compact` keeps your session alive and puts you in control:

1. **O(1) tail-byte scan (`~2.4 ms`):** On `PostInvocation`, the hook seeks directly to the tail of `transcript.jsonl` to read the latest `PLANNER_RESPONSE` token count — constant time whether the transcript is 50 KB or 50 MB.
2. **Threshold trigger (`compactAtTokens: 200000`):** Once active context crosses 200k tokens (and every `+30k` thereafter), it scores all tool calls using the active scorer (`hybrid` / `local` / `jev`) with:
   - **Substantive goal extraction:** skips short acks (`"yes"`, `"ok"`, `"continue"`) and pins the original request + last 3 substantive user prompts.
   - **6-stage state fitter:** packs conversation state under 25k tokens for Jev and fans out concurrent batches under 30k tokens per request (`std::thread::scope`).
3. **Durable artifact (`<artifactDir>/jev-anchors.md`):** Writes exact kept file paths, line ranges, unresolved errors, and key commands into an Antigravity artifact that is deterministically preserved across `/compact`.
4. **Zero-token notification:** Surfaces a concise notice via `metadata.user_markdown` (**0 context tokens** injected into the model) with a copy-ready in-place `/compact` instruction referencing `jev-anchors.md`.

### Running manually
```bash
agy-jev-compact compact <conv-id|transcript.jsonl> --scorer hybrid --anchors-out jev-anchors.md
```

## Retry-Loop Breaker

Coding agents frequently burn 30–50k tokens retrying the exact same failing test or build command 4–5 times in a row without editing any files.

- Tracks consecutive identical failing commands per session in a lightweight state file.
- When a command fails **twice in a row** (`loopGuardMaxFailures: 2`) with **zero mutating edits** (`edit_file`, `write_file`, `Edit`, `Write`, `apply_patch`) in between, the 3rd identical attempt is blocked in `PreToolUse` with a crisp message telling the agent to inspect the error or edit code first.
- Resets immediately as soon as any file is edited or any command succeeds.
- Configure via `enableLoopGuard` and `loopGuardMaxFailures` in `~/.gemini/config/agy-jev-compact.json`.
