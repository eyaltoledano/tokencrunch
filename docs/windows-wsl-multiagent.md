# Windows 10/11 + WSL2 + Heavy Multi-Agent Claude Code Guide

`tokencrunch` is designed to run safely under native Windows Claude Code spawning Git Bash or PowerShell, executing builds inside WSL2 (`wsl -d Ubuntu -u root bash -c '...'` or `wsl ... bash /mnt/c/.../script.sh`), with 1 lead session + 8–12 parallel builder subagents running 10+ hours.

---

## 1. Install on Native Windows (`x86_64-pc-windows-msvc`)

Pick any one of these three methods:

```powershell
# Option A: npm (downloads verified tokencrunch-windows-x64.exe from GitHub Releases)
npm install -g tokencrunch

# Option B: Cargo (builds native MSVC binary from crates.io)
cargo install tokencrunch

# Option C: Prebuilt Zip (zero toolchain required)
# Download tokencrunch-windows-x64.zip from https://github.com/eyaltoledano/tokencrunch/releases/latest
# Extract tokencrunch.exe onto a folder on PATH (e.g. C:\Users\<you>\.local\bin)
```

Verify from PowerShell or Git Bash:

```bash
tokencrunch doctor
```

---

## 2. Recommended Safe Start: `"distill-only"` Mode

If you are deploying onto an active multi-agent build fleet and want **zero behavioral changes** except shrinking noisy build/test logs (with full verbatim spill logs always saved to disk):

```bash
# Repo-local (writes ./.tokencrunch.json)
tokencrunch mode distill-only --project

# Or user-global (writes ~/.gemini/config/tokencrunch.json)
tokencrunch mode distill-only
```

Or drop this exact `.tokencrunch.json` at the root of your repo (works whether `cwd` is `C:\work\repo`, `/c/work/repo`, or `/mnt/c/work/repo`):

```json
{
  "preset": "distill-only",
  "enableCmdDistill": true,
  "cmdDistillMinBytes": 4096,
  "enableReadNarrow": false,
  "readNarrowMinLines": 2000,
  "enableLoopGuard": false,
  "enableRepeatReadGuard": false,
  "enableAutoAnchor": false,
  "hookTimeoutMs": 200
}
```

---

## 3. Full Multi-Agent Config (Lead vs. 8–12 Builder Subagents)

Every subagent inherits the same Claude Code hooks, so `tokencrunch` supports **per-role (`subagent`)** and **per-agent (`agents.<id>`)** overrides inside `.tokencrunch.json`:

```json
{
  "enableCmdDistill": true,
  "cmdDistillMinBytes": 4096,
  "enableReadNarrow": false,
  "readNarrowMinLines": 2000,
  "enableLoopGuard": true,
  "loopGuardMaxFailures": 2,
  "loopGuardAllowPatterns": [
    "^prove_wait",
    "check_status\\.sh",
    "PROVE_RESULT\\.txt"
  ],
  "enableRepeatReadGuard": true,
  "hookTimeoutMs": 200,
  "subagent": {
    "preset": "distill-only",
    "cmdDistillMinBytes": 4096
  },
  "agents": {
    "builder-godot": {
      "enableLoopGuard": true,
      "loopGuardMaxFailures": 4
    }
  }
}
```

How subagents are detected automatically:
- Claude Code hook payload fields (`subagent_id`, `agent_id`, `parent_session_id`, `is_subagent`, `agent_role`), OR
- Environment variables: `TOKENCRUNCH_AGENT_ROLE=subagent`, `CLAUDE_CODE_SUBAGENT=1`, `TOKENCRUNCH_AGENT_ID=<name>`, or `CLAUDE_AGENT_ID=<name>`.

Each `(session_id, agent_id)` gets its own isolated atomic state file (`<state>.tmp.<pid>.<seq>` → rename), so 12 parallel builders never contend or corrupt state.

---

## 4. What `tokencrunch` Does Under WSL2 + Git Bash + `MSYS_NO_PATHCONV=1`

### Sees through `wsl ... bash -c` wrappers
Commands like:
- `wsl -d Ubuntu -u root bash -c 'cmake --build /mnt/c/work/build -j1'`
- `MSYS_NO_PATHCONV=1 wsl.exe -d Ubuntu -- bash -lc "ctest --output-on-failure"`
- `wsl -d Ubuntu -u root bash /mnt/c/work/run_prove.sh`

are unwrapped for skip checks, polling detection, and loop-guard tracking, while preserving `MSYS_NO_PATHCONV=1` and using forward-slash binary/spill paths under Git Bash so MSYS never mangles `/mnt/c/...` paths.

### Native C++ / CTest / Godot / Prove Log Distillation
When output is `>= cmdDistillMinBytes` (default 4 KB):
- **Dropped**: Ninja `[12/340] Building CXX object ...`, CMake `[ 42%] Building ...` / `Scanning dependencies` / `Built target`, CTest `Start N:` / `Test #N: ... Passed`, Godot `PASS:` / `[PASS]`, TAP `ok N - ...`, and `\r` progress bars.
- **Always kept verbatim**: every `FAIL`, `FAILED`, `ERROR`, `SCRIPT ERROR`, `Parse Error`, `Assertion failed`, `***Failed` / `***Timeout` / `***Exception`, `The following tests FAILED:`, `rc=` lines, `checks=N fails=M` lines, hex hashes (`0x...`), timings (`Total Test time`, `ms`, `sec`), and final test summaries.
- **Zero output loss**: the full raw output is ALWAYS spilled verbatim to disk first and its exact path is printed in the footer (`spill: <path> | search: tokencrunch find "<path>" "<query>"`).

### Polling-Safe Loop Guard
Agents waiting on long builds/proves legitimately poll for 30+ minutes. The loop guard **never** trips on:
- Read-only / polling commands (`test -e`, `grep`, `rg`, `tail`, `head`, `cat`, `ls`, `stat`, `find`, `ps`, `pgrep`, `sleep` / `while ... sleep` loops, pipelines like `ls dir | grep READY`, PowerShell `Test-Path` / `Select-String` / `Get-Content`).
- Exit-code-1 "not found yet" commands (`grep`, `rg`, `test`, `[`, `find`, `ls`, `pgrep`).
- Any repeat whose output hash changed since the previous failure.
- Any command matching `loopGuardAllowPatterns` (regexes).
- When it *does* block a true spin loop (identical failing build output 3× with zero file edits), it never fails silently — it prints the exact reason and every bypass option (`retry once`, `TOKENCRUNCH_LOOP_GUARD=0`, `TOKENCRUNCH_DISABLED=1`, or `loopGuardAllowPatterns`).

### Read Safety for Patch-Cutting Builders
- **Read narrowing is OFF by default** (`enableReadNarrow: false`) with a **2,000-line minimum** (`readNarrowMinLines: 2000`) even when opted in.
- Files the agent is editing, just edited, or tasks mentioning `edit` / `patch` / `hunk` / `fix` are **never** narrowed.
- The **Repeat-Read Guard compares mtime, size, AND content hash** (FNV-1a 64-bit) across normalized Windows/WSL/MSYS paths (`C:\...` == `/mnt/c/...` == `/c/...`), so a file modified even within the same 1-second timestamp tick is **never** treated as a repeat read.

---

## 5. Hot Install & Uninstall (Safe While 10 Subagents Are Running)

Installing or uninstalling hooks while subagents are running will **never** corrupt settings JSON or interrupt an in-flight command:

1. **Exact files written by `tokencrunch install claude`**:
   - `--scope user` *(default)*: `%USERPROFILE%\.claude\settings.json` (`~/.claude/settings.json`)
   - `--scope project`: `<repo>\.claude\settings.json`
   - `--scope local`: `<repo>\.claude\settings.local.json`
2. **Automatic timestamped backup first**: before every write or uninstall, `tokencrunch` copies the existing file to `settings.json.bak.<unix_timestamp>` in the same folder.
3. **Atomic replace**: writes to a hidden sibling temp file (`.settings.json.tmp.<pid>`) and atomically renames it into place.
4. **No in-place `.exe` mutation**: running subagents keep using their current command; new tool calls pick up the updated hook cleanly.
5. **Instant kill switch** (zero file edits required): set `TOKENCRUNCH_DISABLED=1` in the environment, or run `tokencrunch uninstall claude --scope <user|project|local>`.

---

## 6. Fail-Open Guarantee (`< 200 ms` Hook Budget)

- Every hook entrypoint (`claude-hook`, `hook`, `codex-hook`) is wrapped in `catch_unwind` and checks the `hookTimeoutMs` budget (default `200 ms`).
- If stdin is malformed, the hook panics, or the budget is exceeded, `tokencrunch` emits `{}` and lets the original tool call and raw output pass through completely unchanged.
- Never blocks on remote network calls during `PreToolUse` under the default `200 ms` budget.

---

## 7. Measuring Per-Subagent Savings & False Cuts

```bash
# Per-session + per-subagent breakdown
tokencrunch stats --by-agent

# Specific session as JSON
tokencrunch stats <session-id> --json
```

Reports:
- Tokens saved per move and per subagent (`lead`, `builder-1`, …)
- Exact guard fire counts (`loop_guard`, `repeat_read_guard`)
- **False-cut signals**: how many times an agent immediately re-ran a distilled command without edits or opened the raw spill log directly right after distillation — giving you an objective signal to tune `extraErrorPatterns` or `cmdDistillMinBytes` if anything important was ever trimmed.
