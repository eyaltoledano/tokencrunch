# Move 1: Streaming Command Distiller & BM25 Log Finder

Large build, test, and diff outputs are the #1 source of context bloat in coding agents. Instead of letting a 400 KB `cargo test` or `ninja` log flood the model's context window, `agy-jev-compact` intercepts bulky command outputs, saves the **complete verbatim output** to disk, and returns a compact, lossless-indexed summary.

## How it works

1. **PreToolUse interception (`hook` / `claude-hook` / `codex-hook`)** wraps qualifying `run_command` / `Bash` / `shell` calls with `agy-jev-compact exec --spill <log> -- <cmd>` (using a hardlinked binary inside the workspace scratch dir so sandboxed execution always succeeds).
2. **Pass-through under threshold:** If combined stdout + stderr is `< 4 KB` (configurable via `cmdDistillMinBytes`), output passes through untouched with zero formatting changes.
3. **Structured distillation (`>= 4 KB`):**
   - Full verbatim output is written to `<artifactDir>/scratch/cmd-logs/step-<id>.log`.
   - ANSI escape codes and carriage-return progress spam are stripped using zero-allocation `Cow<'_, str>`.
   - Binary/NUL output is detected safely and never dumped as garbage.
   - Exit codes preserve Unix signal semantics (`128 + signal`).
   - Output is distilled by shape:
     - **Compiler / test failures:** extracts exact error/panic blocks with verbatim `L<start>-L<end>` line numbers + failing test names (Rust `test ... FAILED`, pytest, Jest/Vitest, Go `--- FAIL:`).
     - **`git diff`:** file-by-file change & hunk map with line ranges.
     - **`rg` / `grep -n`:** grouped by file with hit counts and representative lines.
     - **General logs:** head + error windows + tail + pointer to the exact spill file.

## Searching spilled logs (`find`)

When the agent needs exact lines from any spilled log, it runs:

```bash
agy-jev-compact find <spill.log> "<query>" --top 5
agy-jev-compact find <spill.log> "<query>" --top 5 --jev   # optional Jev semantic rerank
```

- Uses a zero-allocation byte-slice **Okapi BM25** index over overlapping line windows.
- Median latency: **10.6 ms** on a **5.1 MB / 100,000-line** log (Apple M4 Max).
- Returns exact `L<start>-L<end>` verbatim snippets so the model never guesses line numbers.

## Standalone CLI usage

```bash
# Run any command with distillation
agy-jev-compact exec --spill /tmp/build.log --min-bytes 4096 -- cargo test

# Distill stdin in pipes (used by Pi's tool_result hook)
cargo test 2>&1 | agy-jev-compact distill --cmd "cargo test" --spill /tmp/test.log
```

## Per-repo custom patterns (`.agy-jev-compact.json`)

Drop a `.agy-jev-compact.json` file in any repository root to tune distillation for project-specific tools:

```json
{
  "cmdDistillMinBytes": 4096,
  "errorPatterns": ["FATAL_KERNEL", "CUDA_ERROR"],
  "noisePatterns": ["[ninja]", "downloading crate"],
  "skipCommands": ["my-json-exporter"]
}
```

Commands that pipe structured data (`jq`, `awk`, `|`), interactive shells, or anything listed in `skipCommands` are automatically left untouched.
