use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::jev::{noul_answer, JevAsker, JevQuestions, NoulQuestion};
use crate::metrics::{now_unix, record, MetricEvent};

const MAX_ERROR_CLUSTERS: usize = 24;
const MAX_ERROR_LINES_TOTAL: usize = 200;
const MAX_METRIC_LINES: usize = 32;
const HEAD_LINES: usize = 10;
const TAIL_LINES: usize = 16;

pub fn resolve_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        let name = Path::new(&sh)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "zsh" | "bash" | "sh" | "bash.exe" | "sh.exe" | "pwsh.exe" | "powershell.exe"
        ) && Path::new(&sh).is_file()
        {
            return sh;
        }
    }
    #[cfg(windows)]
    {
        for candidate in [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files (x86)\Git\bin\bash.exe",
            r"C:\msys64\usr\bin\bash.exe",
        ] {
            if Path::new(candidate).is_file() {
                return candidate.to_string();
            }
        }
        // Check PATH for bash.exe (Git Bash / MSYS2)
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join("bash.exe");
                if cand.is_file() {
                    return cand.display().to_string();
                }
            }
        }
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if let Ok(path_var) = std::env::var("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let cand = dir.join(candidate);
                    if cand.is_file() {
                        return cand.display().to_string();
                    }
                }
            }
        }
        return "cmd.exe".to_string();
    }
    #[cfg(not(windows))]
    {
        if cfg!(target_os = "macos") && Path::new("/bin/zsh").is_file() {
            return "/bin/zsh".to_string();
        }
        "/bin/sh".to_string()
    }
}

fn build_shell_command(shell: &str, cmd: &str) -> Command {
    let mut c = Command::new(shell);
    let name = Path::new(shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(shell)
        .to_ascii_lowercase();
    match name.as_str() {
        "cmd" | "cmd.exe" => {
            c.arg("/C").arg(cmd);
        }
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => {
            c.args(["-NoProfile", "-NonInteractive", "-Command", cmd]);
        }
        _ => {
            c.arg("-c").arg(cmd);
        }
    }
    c
}

fn exit_status_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

fn write_spill_guaranteed(raw: &[u8], preferred: Option<&Path>) -> Option<String> {
    if let Some(path) = preferred {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(path, raw).is_ok() {
            return Some(crate::config::format_path_for_posix_shell(path));
        }
    }
    // Fail-safe fallback spill in temp_dir so raw output is NEVER lost
    let fallback = std::env::temp_dir()
        .join("tokencrunch-spills")
        .join(format!("spill-{}-{}.log", std::process::id(), now_unix()));
    if let Some(parent) = fallback.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&fallback, raw).is_ok() {
        Some(crate::config::format_path_for_posix_shell(&fallback))
    } else {
        None
    }
}

/// Executes `cmd` via the user's shell (`zsh` on macOS, Git Bash/PowerShell on Windows, `bash`/`sh` on Linux),
/// captures stdout & stderr cleanly without mid-line interleaving, preserves exit status
/// (including Unix signal codes `128 + sig`), spills full raw output if >= `min_bytes`,
/// and emits a hyper-lean distilled view. Always fails open to raw output on any distillation error.
#[allow(dead_code)]
pub fn exec_and_distill(
    cmd: &str,
    spill_path: Option<&Path>,
    min_bytes: usize,
    conversation_id: Option<&str>,
) -> Result<i32, String> {
    exec_and_distill_with_agent(cmd, spill_path, min_bytes, conversation_id, None)
}

pub fn exec_and_distill_with_agent(
    cmd: &str,
    spill_path: Option<&Path>,
    min_bytes: usize,
    conversation_id: Option<&str>,
    agent_id: Option<&str>,
) -> Result<i32, String> {
    let shell = resolve_shell();
    let mut child = build_shell_command(&shell, cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn command with {shell}: {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let t_out = stdout_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut v = Vec::with_capacity(8192);
            let _ = p.read_to_end(&mut v);
            v
        })
    });
    let t_err = stderr_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut v = Vec::with_capacity(4096);
            let _ = p.read_to_end(&mut v);
            v
        })
    });

    let status = child
        .wait()
        .map_err(|e| format!("failed waiting for command: {e}"))?;
    let stdout_bytes = t_out.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr_bytes = t_err.and_then(|h| h.join().ok()).unwrap_or_default();
    let exit_code = exit_status_code(status);

    let mut raw = Vec::with_capacity(stdout_bytes.len() + stderr_bytes.len() + 32);
    raw.extend_from_slice(&stdout_bytes);
    if !stderr_bytes.is_empty() {
        if !raw.is_empty() && !raw.ends_with(b"\n") {
            raw.push(b'\n');
        }
        raw.extend_from_slice(&stderr_bytes);
    }

    if raw.len() < min_bytes {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
        return Ok(exit_code);
    }

    // Spill full raw output verbatim so nothing is ever lost
    let spilled_to = write_spill_guaranteed(&raw, spill_path);

    // Guard against binary stdout (contains NUL in first 4KB)
    if raw[..raw.len().min(4096)].contains(&0) {
        let note = match spilled_to {
            Some(ref p) => format!(
                "[tokencrunch: binary output ({}) spilled verbatim to {p}]\n",
                format_bytes(raw.len())
            ),
            None => format!(
                "[tokencrunch: binary output ({}) suppressed]\n",
                format_bytes(raw.len())
            ),
        };
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(note.as_bytes());
        let _ = out.flush();
        return Ok(exit_code);
    }

    let raw_text = String::from_utf8_lossy(&raw);
    let exe_hint = std::env::current_exe()
        .ok()
        .map(|p| crate::config::format_path_for_posix_shell(&p));
    let cfg = crate::config::Config::load(None);
    let distilled_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        distill_text_with_rules(
            &raw_text,
            spilled_to.as_deref(),
            exe_hint.as_deref(),
            &cfg.extra_error_patterns,
            &cfg.extra_noise_patterns,
        )
    }));

    let Ok(distilled) = distilled_res else {
        // Fail open: never lose output if distillation panics
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
        return Ok(exit_code);
    };

    if distilled.len() * 4 >= raw.len() * 3 {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
    } else {
        if let Some(cid) = conversation_id {
            let est_saved = raw.len().saturating_sub(distilled.len()) / 4;
            record(
                cid,
                &MetricEvent::CmdDistill {
                    ts: now_unix(),
                    raw_bytes: raw.len(),
                    out_bytes: distilled.len(),
                    est_tokens_saved: est_saved,
                    agent_id: agent_id.map(str::to_string),
                },
            );
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(distilled.as_bytes());
        let _ = out.flush();
    }

    Ok(exit_code)
}

/// Reads raw output from `stdin`, spills verbatim to `spill_path` if `>= min_bytes`,
/// and writes the distilled view (or raw input if small / <25% savings) to `stdout`.
/// Ideal for Pi's `tool_result` hook and shell pipelines.
pub fn distill_stdin(
    spill_path: Option<&Path>,
    min_bytes: usize,
    conversation_id: Option<&str>,
) -> Result<(), String> {
    let mut raw = Vec::new();
    std::io::stdin()
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed reading stdin: {e}"))?;

    if raw.len() < min_bytes {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
        return Ok(());
    }

    let spilled_to = write_spill_guaranteed(&raw, spill_path);

    if raw[..raw.len().min(4096)].contains(&0) {
        let note = match spilled_to {
            Some(ref p) => format!(
                "[tokencrunch: binary output ({}) spilled verbatim to {p}]\n",
                format_bytes(raw.len())
            ),
            None => format!(
                "[tokencrunch: binary output ({}) suppressed]\n",
                format_bytes(raw.len())
            ),
        };
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(note.as_bytes());
        let _ = out.flush();
        return Ok(());
    }

    let raw_text = String::from_utf8_lossy(&raw);
    let cfg = crate::config::Config::load(None);
    let distilled_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        distill_text_with_rules(
            &raw_text,
            spilled_to.as_deref(),
            None,
            &cfg.extra_error_patterns,
            &cfg.extra_noise_patterns,
        )
    }));
    let Ok(distilled) = distilled_res else {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
        return Ok(());
    };

    if distilled.len() * 4 >= raw.len() * 3 {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&raw);
        let _ = out.flush();
    } else {
        if let Some(cid) = conversation_id {
            record(
                cid,
                &MetricEvent::CmdDistill {
                    ts: now_unix(),
                    raw_bytes: raw.len(),
                    out_bytes: distilled.len(),
                    est_tokens_saved: raw.len().saturating_sub(distilled.len()) / 4,
                    agent_id: None,
                },
            );
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(distilled.as_bytes());
        let _ = out.flush();
    }
    Ok(())
}

/// Zero-allocation fast path when a line contains neither ESC (`0x1b`) nor `\r`.
pub fn strip_ansi_and_cr(line: &str) -> Cow<'_, str> {
    let raw_bytes = line.as_bytes();
    if !raw_bytes.contains(&0x1b) && !raw_bytes.contains(&b'\r') {
        return Cow::Borrowed(line);
    }

    let effective = if raw_bytes.contains(&b'\r') {
        line.rsplit('\r')
            .find(|seg| !seg.trim().is_empty())
            .unwrap_or("")
    } else {
        line
    };

    let bytes = effective.as_bytes();
    if !bytes.contains(&0x1b) {
        return Cow::Borrowed(effective);
    }

    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        if bytes[i] == 0x1b {
            if i + 1 < len && bytes[i + 1] == b'[' {
                i += 2;
                while i < len && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
                continue;
            } else if i + 1 < len && bytes[i + 1] == b']' {
                i += 2;
                while i < len && bytes[i] != 0x07 {
                    if bytes[i] == 0x1b && i + 1 < len && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                if i < len && bytes[i] == 0x07 {
                    i += 1;
                }
                continue;
            }
            i += 1;
            continue;
        }
        let ch = effective[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    Cow::Owned(out)
}

fn has_nonzero_kv(lower: &str, key: &str) -> bool {
    let mut rest = lower;
    while let Some(idx) = rest.find(key) {
        let after = &rest[idx + key.len()..];
        let digits: String = after
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if let Ok(v) = digits.parse::<i64>() {
            if v != 0 {
                return true;
            }
        }
        rest = after;
    }
    false
}

fn contains_hex_hash(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 6 <= bytes.len() {
        if bytes[i] == b'0' && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
            let mut j = i + 2;
            let mut hex_digits = 0usize;
            while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'-') {
                if bytes[j].is_ascii_hexdigit() {
                    hex_digits += 1;
                }
                j += 1;
            }
            if hex_digits >= 4 {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_ninja_progress(trimmed: &str) -> bool {
    // Matches `[12/340] Building CXX object ...`, `[1/4] Linking ...`, etc.
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some((frac, after)) = rest.split_once("] ") else {
        return false;
    };
    let Some((a, b)) = frac.split_once('/') else {
        return false;
    };
    let a = a.trim();
    let b = b.trim();
    if a.is_empty()
        || b.is_empty()
        || !a.bytes().all(|c| c.is_ascii_digit())
        || !b.bytes().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let al = after.trim_start();
    // Never classify Ninja failure lines as progress
    !al.starts_with("FAILED") && !al.starts_with("ERROR") && !al.contains("error:")
}

fn is_ctest_passing_line(trimmed: &str) -> bool {
    // ` 12/300 Test  #12: mesh_basic ......................   Passed    0.12 sec`
    // or `        Start  12: mesh_basic`
    if trimmed.starts_with("Start ") && trimmed.contains(':') && !trimmed.contains("FAIL") {
        return true;
    }
    if trimmed.contains("Test #") && trimmed.contains("Passed") && !trimmed.contains("Failed") {
        return true;
    }
    false
}

fn is_ctest_failing_line(trimmed: &str) -> bool {
    (trimmed.contains("Test #")
        && (trimmed.contains("***Failed")
            || trimmed.contains("***Timeout")
            || trimmed.contains("***Exception")
            || trimmed.contains("***Not Run")
            || trimmed.contains("Subprocess aborted")))
        || trimmed.starts_with("The following tests FAILED:")
        || (trimmed.contains(" - ") && (trimmed.contains("(Failed)") || trimmed.contains("(Timeout)") || trimmed.contains("(SEGFAULT)") || trimmed.contains("(Subprocess aborted)")))
}

fn is_error_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_ctest_failing_line(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("error")
        || lower.contains("error[e")
        || lower.contains(": error:")
        || lower.contains(": error c")
        || lower.contains(": fatal error")
        || lower.contains("] error:")
        || lower.contains("script error:")
        || lower.contains("user error:")
        || lower.contains("parse error:")
        || lower.contains("cmake error")
        || lower.contains("ninja: build stopped")
        || lower.contains("ninja: error:")
        || lower.contains("ld returned 1")
        || lower.contains("lnk20")
        || lower.starts_with("fatal:")
        || lower.starts_with("panic")
        || lower.contains("panicked at")
        || lower.starts_with("traceback (most recent")
        || lower.contains("assertionerror")
        || lower.contains("assertion failed")
        || lower.contains("assertion `")
        || lower.starts_with("fail ")
        || lower.starts_with("fail:")
        || lower.starts_with("[fail]")
        || lower.starts_with("failed:")
        || lower.starts_with("--- fail:")
        || lower.starts_with("not ok ")
        || lower.contains(" ... failed")
        || lower.contains("test result: failed")
        || lower.contains("undefined reference")
        || lower.contains("segmentation fault")
        || lower.contains("segfault")
        || lower.starts_with("exception:")
        || has_nonzero_kv(&lower, "rc=")
        || has_nonzero_kv(&lower, "fails=")
        || trimmed.starts_with("✗ ")
        || trimmed.starts_with("× ")
        || trimmed.starts_with("FAIL ")
        || trimmed.starts_with("FAIL:")
        || trimmed.starts_with("FAILED ")
        || trimmed.starts_with("FAILED:")
        || trimmed.starts_with("ERROR:")
        || trimmed.starts_with("SCRIPT ERROR:")
        || trimmed.starts_with("E   ")
        || trimmed.starts_with("<<<<<<<")
}

fn extract_failing_test_name(line: &str) -> Option<&str> {
    let t = line.trim();
    // Cargo: `test foo::bar ... FAILED`
    if let Some(rest) = t.strip_prefix("test ") {
        if let Some(name) = rest.strip_suffix(" ... FAILED") {
            return Some(name.trim());
        }
    }
    // CTest: `12/300 Test #12: solver_smoke ...***Failed 0.42 sec`
    if let Some(idx) = t.find("Test #") {
        if t.contains("***Failed") || t.contains("***Timeout") || t.contains("***Exception") {
            let after = &t[idx + 6..];
            if let Some((_, name_rest)) = after.split_once(':') {
                let name = name_rest
                    .trim_start()
                    .split(|c: char| c.is_whitespace() || c == '.')
                    .next()
                    .unwrap_or("");
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    // CTest summary list: `12 - solver_smoke (Failed)`
    if let Some((num, rest)) = t.split_once(" - ") {
        if !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
            && (rest.contains("(Failed)") || rest.contains("(Timeout)") || rest.contains("(SEGFAULT)"))
        {
            return rest.split_whitespace().next();
        }
    }
    // Go: `--- FAIL: TestSomething (0.01s)`
    if let Some(rest) = t.strip_prefix("--- FAIL: ") {
        return rest.split_whitespace().next();
    }
    // Godot / Prove: `FAIL: test_name` or `[FAIL] test_name`
    if let Some(rest) = t.strip_prefix("FAIL: ").or_else(|| t.strip_prefix("[FAIL] ")) {
        return rest.split_whitespace().next();
    }
    // TAP: `not ok 12 - test_name`
    if let Some(rest) = t.strip_prefix("not ok ") {
        if let Some((_, name)) = rest.split_once(" - ") {
            return name.split_whitespace().next();
        }
        return rest.split_whitespace().nth(1);
    }
    // Pytest: `FAILED tests/test_a.py::test_fn - ...`
    if let Some(rest) = t.strip_prefix("FAILED ") {
        return rest.split_whitespace().next();
    }
    // Vitest / Jest: `FAIL src/foo.test.ts`
    if let Some(rest) = t.strip_prefix("FAIL ") {
        return rest.split_whitespace().next();
    }
    None
}

fn is_warning_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.starts_with("warning:")
        || lower.starts_with("warning[")
        || lower.contains(": warning:")
        || lower.starts_with("warn ")
}

fn is_section_header(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("diff --git ")
        || t.starts_with("Running ")
        || t.starts_with("running ")
        || t.starts_with("Test Suites:")
        || t.starts_with("=== ")
        || t.starts_with("FAIL ")
        || t.starts_with("failures:")
        || t.starts_with("Summary of ")
}

fn normalize_warning_sig(line: &str) -> String {
    let after_warn = if let Some(idx) = line.to_ascii_lowercase().find("warning") {
        &line[idx..]
    } else {
        line
    };
    let mut out = String::with_capacity(after_warn.len().min(96));
    for ch in after_warn.chars().take(96) {
        if ch.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn try_distill_git_diff(
    lines: &[Cow<'_, str>],
    raw_bytes: usize,
    spill_path: Option<&str>,
    bin_hint: Option<&str>,
) -> Option<String> {
    let diff_headers = lines.iter().filter(|l| l.starts_with("diff --git ")).count();
    if diff_headers < 2 {
        return None;
    }

    struct FileDiff {
        path: String,
        start_line: usize,
        end_line: usize,
        adds: usize,
        dels: usize,
        hunks: Vec<String>,
        conflicts: Vec<usize>,
    }

    let mut files: Vec<FileDiff> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let ln = idx + 1;
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = files.last_mut() {
                prev.end_line = ln.saturating_sub(1);
            }
            let path = rest
                .split_whitespace()
                .nth(1)
                .unwrap_or(rest)
                .trim_start_matches("b/")
                .to_string();
            files.push(FileDiff {
                path,
                start_line: ln,
                end_line: lines.len(),
                adds: 0,
                dels: 0,
                hunks: Vec::new(),
                conflicts: Vec::new(),
            });
        } else if let Some(cur) = files.last_mut() {
            if line.starts_with("@@ ") {
                if cur.hunks.len() < 4 {
                    let preview: String = line.chars().take(72).collect();
                    cur.hunks.push(format!("L{ln}: {preview}"));
                }
            } else if line.starts_with('+') && !line.starts_with("+++") {
                cur.adds += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                cur.dels += 1;
            }
            if line.starts_with("<<<<<<<") {
                cur.conflicts.push(ln);
            }
        }
    }

    let total_adds: usize = files.iter().map(|f| f.adds).sum();
    let total_dels: usize = files.iter().map(|f| f.dels).sum();

    let mut out = format!(
        "── git diff map ({} files, +{} / -{}) ──\n",
        files.len(),
        total_adds,
        total_dels
    );
    for f in files.iter().take(40) {
        out.push_str(&format!(
            "  L{}-L{}: {} (+{}/-{})\n",
            f.start_line, f.end_line, f.path, f.adds, f.dels
        ));
        for h in &f.hunks {
            out.push_str(&format!("    {h}\n"));
        }
        if !f.conflicts.is_empty() {
            out.push_str(&format!("    CONFLICT markers at lines: {:?}\n", f.conflicts));
        }
    }
    if files.len() > 40 {
        out.push_str(&format!(
            "  (+{} more files in spill log)\n",
            files.len() - 40
        ));
    }

    append_footer(&mut out, raw_bytes, lines.len(), 0, 0, 0, spill_path, bin_hint);
    Some(out)
}

fn try_distill_search_hits(
    lines: &[Cow<'_, str>],
    raw_bytes: usize,
    spill_path: Option<&str>,
    bin_hint: Option<&str>,
) -> Option<String> {
    if lines.len() < 30 {
        return None;
    }
    // Never misclassify compiler/test/Godot error logs as search hits
    if lines.iter().any(|l| {
        let t = l.trim();
        t.contains(": error:")
            || t.contains("SCRIPT ERROR:")
            || t.starts_with("FAILED:")
            || t.contains("Test #")
            || is_ninja_progress(t)
    }) {
        return None;
    }
    let mut matched = 0usize;
    let mut non_empty = 0usize;
    let mut groups: BTreeMap<String, (usize, usize, usize, Vec<String>)> = BTreeMap::new();

    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        non_empty += 1;
        let Some((path, rest)) = t.split_once(':') else {
            continue;
        };
        if path.is_empty() || path.contains(' ') {
            continue;
        }
        let Some((lnum, body)) = rest.split_once(':') else {
            continue;
        };
        if lnum.is_empty() || !lnum.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        matched += 1;
        let ln = idx + 1;
        let entry = groups
            .entry(path.to_string())
            .or_insert_with(|| (0, ln, ln, Vec::new()));
        entry.0 += 1;
        entry.2 = ln;
        if entry.3.len() < 2 {
            let snippet: String = body.trim().chars().take(90).collect();
            entry.3.push(format!("{lnum}: {snippet}"));
        }
    }

    if non_empty == 0 || matched * 100 / non_empty < 65 || groups.len() < 2 {
        return None;
    }

    let mut ranked: Vec<_> = groups.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));

    let mut out = format!(
        "── search hits grouped ({matched} matches across {} files) ──\n",
        ranked.len()
    );
    for (path, (cnt, first, last, samples)) in ranked.iter().take(25) {
        out.push_str(&format!(
            "  {path}: {cnt} hit(s) [spill L{first}-L{last}]\n"
        ));
        for s in samples {
            out.push_str(&format!("    {s}\n"));
        }
    }
    if ranked.len() > 25 {
        out.push_str(&format!(
            "  (+{} more files in spill log)\n",
            ranked.len() - 25
        ));
    }

    append_footer(&mut out, raw_bytes, lines.len(), 0, 0, 0, spill_path, bin_hint);
    Some(out)
}

#[allow(dead_code)]
pub fn distill_text(raw: &str, spill_path: Option<&str>) -> String {
    distill_text_with_rules(raw, spill_path, None, &[], &[])
}

pub fn distill_text_with_rules(
    raw: &str,
    spill_path: Option<&str>,
    bin_hint: Option<&str>,
    extra_error_patterns: &[String],
    extra_noise_patterns: &[String],
) -> String {
    let raw_bytes = raw.len();
    let lines: Vec<Cow<'_, str>> = raw.lines().map(strip_ansi_and_cr).collect();
    let total_lines = lines.len();

    if let Some(diff_view) = try_distill_git_diff(&lines, raw_bytes, spill_path, bin_hint) {
        return diff_view;
    }
    if let Some(search_view) = try_distill_search_hits(&lines, raw_bytes, spill_path, bin_hint) {
        return search_view;
    }

    let extra_err_lower: Vec<String> = extra_error_patterns
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let extra_noise_lower: Vec<String> = extra_noise_patterns
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut head: Vec<(usize, &str)> = Vec::new();
    let mut error_indices: Vec<usize> = Vec::new();
    let mut metric_lines: Vec<(usize, &str)> = Vec::new();
    let mut failing_tests: BTreeSet<String> = BTreeSet::new();
    let mut warning_groups: HashMap<String, (usize, usize)> = HashMap::new();
    let mut sections: Vec<(usize, String)> = Vec::new();
    let mut dedup_suppressed = 0usize;
    let mut compiling_count = 0usize;
    let mut passing_tests_count = 0usize;
    let mut progress_suppressed = 0usize;

    let mut prev_norm: Option<&str> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_progress_spam(trimmed) {
            progress_suppressed += 1;
            continue;
        }
        let line_no = idx + 1;
        if prev_norm == Some(trimmed) {
            dedup_suppressed += 1;
            continue;
        }
        prev_norm = Some(trimmed);

        let line_lower = if !extra_err_lower.is_empty() || !extra_noise_lower.is_empty() {
            Some(trimmed.to_ascii_lowercase())
        } else {
            None
        };

        let is_custom_noise = line_lower
            .as_deref()
            .map(|l| extra_noise_lower.iter().any(|p| l.contains(p.as_str())))
            .unwrap_or(false);
        let is_custom_err = line_lower
            .as_deref()
            .map(|l| extra_err_lower.iter().any(|p| l.contains(p.as_str())))
            .unwrap_or(false);
        let is_err = is_custom_err || is_error_line(line.as_ref());

        if !is_err
            && (is_custom_noise
                || is_ninja_progress(trimmed)
                || trimmed.starts_with("Compiling ")
                || trimmed.starts_with("Building ")
                || trimmed.starts_with("Downloading ")
                || trimmed.starts_with("Scanning dependencies")
                || trimmed.starts_with("Built target ")
                || trimmed.starts_with("Consolidate compiler generated")
                || trimmed.starts_with("make[")
                || (trimmed.starts_with('[') && trimmed.contains("%] ")))
        {
            compiling_count += 1;
            continue;
        } else if !is_err
            && (is_ctest_passing_line(trimmed)
                || trimmed.ends_with(" ... ok")
                || trimmed.starts_with("PASS ")
                || trimmed.starts_with("PASS:")
                || trimmed.starts_with("[PASS]")
                || trimmed.starts_with("✓ ")
                || trimmed.starts_with("ok  \t")
                || (trimmed.starts_with("ok ") && trimmed.contains(" - "))
                || trimmed.starts_with("[ RUN      ]")
                || trimmed.starts_with("[       OK ]"))
        {
            passing_tests_count += 1;
            continue;
        }

        if head.len() < HEAD_LINES {
            head.push((line_no, line.as_ref()));
        }

        if let Some(tname) = extract_failing_test_name(line.as_ref()) {
            if failing_tests.len() < 40 {
                failing_tests.insert(tname.to_string());
            }
        }

        if is_err {
            error_indices.push(idx);
        } else if is_warning_line(line.as_ref()) {
            let sig = normalize_warning_sig(line.as_ref());
            let entry = warning_groups.entry(sig).or_insert((0, line_no));
            entry.0 += 1;
        } else if is_metric_line(trimmed) && metric_lines.len() < MAX_METRIC_LINES {
            metric_lines.push((line_no, trimmed));
        }
        if is_section_header(line.as_ref()) && sections.len() < 16 {
            let preview: String = trimmed.chars().take(100).collect();
            sections.push((line_no, preview));
        }
    }

    let mut clusters: Vec<(usize, usize)> = Vec::new();
    for &idx in &error_indices {
        let start = idx.saturating_sub(2);
        let end = (idx + 2).min(total_lines.saturating_sub(1));
        if let Some(last) = clusters.last_mut() {
            if start <= last.1 + 2 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        clusters.push((start, end));
    }

    let mut tail: Vec<(usize, &str)> = Vec::new();
    for (idx, line) in lines.iter().enumerate().rev() {
        let t = line.trim();
        if !t.is_empty()
            && !is_progress_spam(t)
            && !is_ninja_progress(t)
            && !is_ctest_passing_line(t)
            && !t.starts_with("PASS:")
            && !t.starts_with("[PASS]")
        {
            tail.push((idx + 1, line.as_ref()));
            if tail.len() >= TAIL_LINES {
                break;
            }
        }
    }
    tail.reverse();

    let mut out = String::with_capacity(4096);

    if !failing_tests.is_empty() {
        let joined: Vec<&str> = failing_tests.iter().map(String::as_str).collect();
        out.push_str(&format!("── failing tests ({}) ──\n  {}\n\n", joined.len(), joined.join(", ")));
    }

    if !metric_lines.is_empty() {
        out.push_str("── key metrics & summary ──\n");
        for (ln, m) in &metric_lines {
            out.push_str(&format!("  L{ln}: {m}\n"));
        }
        out.push('\n');
    }

    if !head.is_empty() {
        out.push_str("── head ──\n");
        for (_, l) in &head {
            out.push_str(l);
            out.push('\n');
        }
    }
    dedup_suppressed += progress_suppressed;

    if sections.len() >= 2 {
        out.push_str("\n── sections (spill line map) ──\n");
        for (ln, label) in &sections {
            out.push_str(&format!("  L{ln}: {label}\n"));
        }
    }

    if !clusters.is_empty() {
        out.push_str(&format!(
            "\n── errors/failures ({} hit(s) in {} cluster(s)) ──\n",
            error_indices.len(),
            clusters.len()
        ));
        let mut emitted_lines = 0usize;
        let mut shown_clusters = 0usize;
        for &(start, end) in &clusters {
            if shown_clusters >= MAX_ERROR_CLUSTERS || emitted_lines >= MAX_ERROR_LINES_TOTAL {
                break;
            }
            out.push_str(&format!("[L{}-L{}]\n", start + 1, end + 1));
            for i in start..=end {
                if emitted_lines >= MAX_ERROR_LINES_TOTAL {
                    out.push_str("  … (cluster truncated)\n");
                    break;
                }
                out.push_str(lines[i].as_ref());
                out.push('\n');
                emitted_lines += 1;
            }
            shown_clusters += 1;
        }
        if clusters.len() > shown_clusters {
            let remaining: Vec<String> = clusters[shown_clusters..]
                .iter()
                .take(12)
                .map(|(s, e)| format!("L{}-L{}", s + 1, e + 1))
                .collect();
            out.push_str(&format!(
                "  (+{} more error cluster(s) at: {})\n",
                clusters.len() - shown_clusters,
                remaining.join(", ")
            ));
            // Guarantee every remaining error/failure hit line itself is still preserved verbatim
            let mut extra_emitted = 0usize;
            for &(s, e) in &clusters[shown_clusters..] {
                for &err_i in &error_indices {
                    if err_i >= s && err_i <= e && extra_emitted < 120 {
                        out.push_str(&format!("  L{}: {}\n", err_i + 1, lines[err_i].as_ref()));
                        extra_emitted += 1;
                    }
                }
            }
        }
    }

    if !warning_groups.is_empty() {
        let mut sorted: Vec<(String, usize, usize)> = warning_groups
            .into_iter()
            .map(|(sig, (cnt, first))| (sig, cnt, first))
            .collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1));
        let total_w: usize = sorted.iter().map(|x| x.1).sum();
        out.push_str(&format!("\n── warnings ({total_w} total) ──\n"));
        for (sig, cnt, first) in sorted.into_iter().take(5) {
            out.push_str(&format!("  {cnt}x {sig} (first L{first})\n"));
        }
    }

    let head_end = head.last().map(|(n, _)| *n).unwrap_or(0);
    let unique_tail: Vec<(usize, &str)> = tail.into_iter().filter(|(n, _)| *n > head_end).collect();
    if !unique_tail.is_empty() {
        let first_t = unique_tail.first().map(|(n, _)| *n).unwrap_or(0);
        let last_t = unique_tail.last().map(|(n, _)| *n).unwrap_or(0);
        out.push_str(&format!("\n── tail (L{first_t}-L{last_t}) ──\n"));
        for (_, l) in &unique_tail {
            out.push_str(l);
            out.push('\n');
        }
    }

    append_footer(
        &mut out,
        raw_bytes,
        total_lines,
        compiling_count,
        passing_tests_count,
        dedup_suppressed,
        spill_path,
        bin_hint,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn append_footer(
    out: &mut String,
    raw_bytes: usize,
    total_lines: usize,
    compiling_count: usize,
    passing_tests_count: usize,
    dedup_suppressed: usize,
    spill_path: Option<&str>,
    bin_hint: Option<&str>,
) {
    let out_bytes = out.len();
    let saved_pct = if raw_bytes > 0 {
        (raw_bytes.saturating_sub(out_bytes) * 100) / raw_bytes
    } else {
        0
    };
    let est_tokens_saved = raw_bytes.saturating_sub(out_bytes) / 4;
    let mut footer = format!(
        "\n[tokencrunch: {} → {} ({}% saved, ~{} tok, {} lines",
        format_bytes(raw_bytes),
        format_bytes(out_bytes),
        saved_pct,
        format_k(est_tokens_saved),
        total_lines
    );
    if compiling_count > 0 {
        footer.push_str(&format!(", {compiling_count} build/compile lines"));
    }
    if passing_tests_count > 0 {
        footer.push_str(&format!(", {passing_tests_count} passing tests"));
    }
    if dedup_suppressed > 0 {
        footer.push_str(&format!(", {dedup_suppressed} dup lines"));
    }
    footer.push(')');
    if let Some(path) = spill_path {
        let bin = bin_hint.unwrap_or("tokencrunch");
        footer.push_str(&format!(
            " | spill: {path} | search: {bin} find \"{path}\" \"<query>\""
        ));
    }
    footer.push_str("]\n");
    out.push_str(&footer);
}

/// Returns true for noisy progress-bar lines (git fetch/push percentages, Blender render samples,
/// curl/wget progress meters) that should be stripped before head/tail distillation.
fn is_progress_spam(trimmed: &str) -> bool {
    // Git fetch/push/clone progress spam
    for prefix in [
        "Receiving objects:",
        "Resolving deltas:",
        "Counting objects:",
        "Compressing objects:",
        "Writing objects:",
        "Enumerating objects:",
        "Updating files:",
        "remote: Counting objects:",
        "remote: Compressing objects:",
        "remote: Enumerating objects:",
        "remote: Total ",
    ] {
        if trimmed.starts_with(prefix) && trimmed.contains('%') {
            return true;
        }
    }
    // Blender render sample / tile progress spam
    if trimmed.starts_with("Fra:")
        && (trimmed.contains(" | Sample ")
            || trimmed.contains(" | Path Tracing Tile ")
            || trimmed.contains(" | Remaining:"))
    {
        return true;
    }
    false
}

/// Returns true for high-signal quantitative benchmark, metric, or test-summary lines
/// (e.g. PSNR, SSIM, latency ms, fps, pass/fail totals) worth preserving verbatim.
pub fn is_metric_line(trimmed: &str) -> bool {
    if trimmed.len() < 4 || trimmed.len() > 300 {
        return false;
    }
    if contains_hex_hash(trimmed) {
        return true;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in [
        "psnr",
        "ssim",
        "lpips",
        "mse=",
        "rmse",
        "fps",
        "ms/frame",
        "gb/s",
        "mb/s",
        "test result:",
        "[  passed  ]",
        "[  failed  ]",
        "tests passed",
        "tests failed",
        "% tests passed",
        "total test time",
        "checks=",
        "fails=",
        "rc=",
        "godot engine",
        "asserts:",
        "total time:",
        "elapsed",
        "median:",
        "p95",
        "p99",
        "reduction (",
        "agreement=",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

fn format_bytes(b: usize) -> String {
    if b >= 1024 * 1024 {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn format_k(n: usize) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        format!("{n}")
    }
}

/// Fast zero-allocation ASCII case-insensitive substring count.
#[inline]
fn count_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> u16 {
    let nlen = needle_lower.len();
    if nlen == 0 || haystack.len() < nlen {
        return 0;
    }
    let first = needle_lower[0];
    let last = haystack.len() - nlen;
    let mut count = 0u16;
    let mut i = 0;
    while i <= last {
        if haystack[i].to_ascii_lowercase() == first {
            let mut matched = true;
            for j in 1..nlen {
                if haystack[i + j].to_ascii_lowercase() != needle_lower[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                count = count.saturating_add(1);
                i += nlen;
                continue;
            }
        }
        i += 1;
    }
    count
}

#[inline]
fn count_approx_tokens_bytes(line: &[u8]) -> usize {
    let mut toks = 0usize;
    let mut in_word = false;
    for &b in line {
        if b.is_ascii_whitespace() {
            in_word = false;
        } else if !in_word {
            toks += 1;
            in_word = true;
        }
    }
    toks.max(1)
}

/// Zero-dependency, zero-per-line-allocation Okapi BM25 search over a spill log.
/// When `jev_asker` is provided (`find --jev`), BM25 recalls up to 20 candidate windows in ~5ms
/// and Jev semantically reranks them in a single `noul` request.
#[allow(dead_code)]
pub fn find_in_log(path: &Path, query: &str, top_k: usize) -> Result<String, String> {
    find_in_log_with_jev(path, query, top_k, None, 0.5)
}

pub fn find_in_log_with_jev(
    path: &Path,
    query: &str,
    top_k: usize,
    jev_asker: Option<&dyn JevAsker>,
    keep_threshold: f64,
) -> Result<String, String> {
    let raw = fs::read(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    if raw.is_empty() {
        return Ok("(empty file)\n".to_string());
    }

    let q_lower = query.to_ascii_lowercase();
    let q_lower_bytes = q_lower.as_bytes();
    let q_terms = tokenize_ascii(&q_lower);
    if q_terms.is_empty() {
        return Err("empty query".to_string());
    }
    let q_term_bytes: Vec<&[u8]> = q_terms.iter().map(|s| s.as_bytes()).collect();
    let n_terms = q_term_bytes.len();

    let mut line_slices: Vec<&[u8]> = raw.split(|&b| b == b'\n').collect();
    if line_slices.last().map(|s| s.is_empty()).unwrap_or(false) {
        line_slices.pop();
    }
    let num_lines = line_slices.len();
    if num_lines == 0 {
        return Ok("(empty file)\n".to_string());
    }

    let mut line_counts: Vec<Option<Vec<u16>>> = Vec::with_capacity(num_lines);
    let mut line_exact: Vec<bool> = vec![false; num_lines];
    let mut line_err: Vec<bool> = vec![false; num_lines];
    let mut line_tok_len: Vec<usize> = Vec::with_capacity(num_lines);

    for (i, &lbytes) in line_slices.iter().enumerate() {
        line_tok_len.push(count_approx_tokens_bytes(lbytes));
        let mut any_hit = false;
        let mut counts: Option<Vec<u16>> = None;
        for (ti, &tb) in q_term_bytes.iter().enumerate() {
            let c = count_ascii_icase(lbytes, tb);
            if c > 0 {
                let vec = counts.get_or_insert_with(|| vec![0u16; n_terms]);
                vec[ti] = c;
                any_hit = true;
            }
        }
        if any_hit {
            if count_ascii_icase(lbytes, q_lower_bytes) > 0 {
                line_exact[i] = true;
            }
            if let Ok(s) = std::str::from_utf8(lbytes) {
                if is_error_line(s) {
                    line_err[i] = true;
                }
            }
        }
        line_counts.push(counts);
    }

    const WIN: usize = 12;
    const STRIDE: usize = 6;

    struct CandWindow {
        start: usize,
        end: usize,
        tf: Vec<u16>,
        len: usize,
        has_exact: bool,
        has_error: bool,
    }

    let mut total_windows = 0usize;
    let mut total_len = 0usize;
    let mut df = vec![0usize; n_terms];
    let mut candidates: Vec<CandWindow> = Vec::new();

    let mut start = 0usize;
    while start < num_lines {
        let end = (start + WIN).min(num_lines);
        total_windows += 1;
        let w_len: usize = line_tok_len[start..end].iter().sum();
        total_len += w_len;

        if line_counts[start..end].iter().any(Option::is_some) {
            let mut tf = vec![0u16; n_terms];
            let mut has_exact = false;
            let mut has_error = false;
            for idx in start..end {
                if let Some(ref lc) = line_counts[idx] {
                    for ti in 0..n_terms {
                        tf[ti] = tf[ti].saturating_add(lc[ti]);
                    }
                    has_exact |= line_exact[idx];
                    has_error |= line_err[idx];
                }
            }
            for ti in 0..n_terms {
                if tf[ti] > 0 {
                    df[ti] += 1;
                }
            }
            candidates.push(CandWindow {
                start,
                end,
                tf,
                len: w_len,
                has_exact,
                has_error,
            });
        }

        if end == num_lines {
            break;
        }
        start += STRIDE;
    }

    let n_docs = (total_windows as f64).max(1.0);
    let avg_dl = (total_len as f64 / n_docs).max(1.0);
    let k1 = 1.5_f64;
    let b = 0.75_f64;

    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, w)| {
            let mut score = 0.0_f64;
            for ti in 0..n_terms {
                let tf = w.tf[ti] as f64;
                if tf == 0.0 {
                    continue;
                }
                let doc_freq = df[ti] as f64;
                let idf = ((n_docs - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let denom = tf + k1 * (1.0 - b + b * (w.len as f64 / avg_dl));
                score += idf * (tf * (k1 + 1.0)) / denom;
            }
            if w.has_exact {
                score += 4.0;
            }
            if score > 0.0 && w.has_error {
                score *= 1.15;
            }
            (score > 0.0).then_some((i, score))
        })
        .collect();

    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let use_local_onnx = jev_asker.is_none() && crate::rerank::is_available();
    let recall_k = if jev_asker.is_some() || use_local_onnx {
        top_k.max(20)
    } else {
        top_k
    };
    let mut recalled: Vec<(usize, f64)> = Vec::new();
    for (idx, score) in scored {
        let w = &candidates[idx];
        let overlaps = recalled.iter().any(|&(pi, _)| {
            let pw = &candidates[pi];
            w.start < pw.end && pw.start < w.end
        });
        if !overlaps {
            recalled.push((idx, score));
            if recalled.len() >= recall_k {
                break;
            }
        }
    }

    if recalled.is_empty() {
        return Ok(format!(
            "No matches for \"{query}\" in {} ({num_lines} lines).\n",
            path.display()
        ));
    }

    // Optional Jev (or local Ettin-17M ONNX offline) semantic rerank over recalled BM25 windows
    let mut final_picks: Vec<(usize, f64, Option<f64>)> = Vec::new();
    let mut rerank_label = "BM25";
    if let Some(asker) = jev_asker {
        rerank_label = "BM25+Jev";
        let mut snippets = Vec::with_capacity(recalled.len());
        let mut questions: JevQuestions = BTreeMap::new();
        for (rank, &(idx, bm25)) in recalled.iter().enumerate() {
            let w = &candidates[idx];
            let wid = format!("w{}", rank + 1);
            let text = line_slices[w.start..w.end]
                .iter()
                .map(|b| strip_ansi_and_cr(&String::from_utf8_lossy(b)).into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            let clipped: String = text.chars().take(900).collect();
            snippets.push(serde_json::json!({
                "id": wid,
                "lines": format!("L{}-L{}", w.start + 1, w.end),
                "bm25": (bm25 * 100.0).round() / 100.0,
                "text": clipped,
            }));
            questions.insert(
                wid.clone(),
                NoulQuestion::new(format!(
                    "Log snippet {wid} (L{}-L{}) directly answers or provides key evidence for the query",
                    w.start + 1,
                    w.end
                )),
            );
        }
        let state = serde_json::json!({
            "context": "Rerank candidate log windows recalled by BM25 against a developer's query. Answer true only for windows directly relevant to the query.",
            "query": query,
            "windows": snippets,
        });
        if let Ok(resp) = asker.ask(&state, &questions) {
            let mut reranked: Vec<(usize, f64, f64)> = recalled
                .iter()
                .enumerate()
                .filter_map(|(rank, &(idx, bm25))| {
                    let prob = noul_answer(&resp.answers, &format!("w{}", rank + 1)).ok()?;
                    Some((idx, bm25, prob))
                })
                .collect();
            reranked.sort_by(|a, b| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (idx, bm25, prob) in reranked {
                if prob >= keep_threshold || final_picks.is_empty() {
                    final_picks.push((idx, bm25, Some(prob)));
                    if final_picks.len() >= top_k {
                        break;
                    }
                }
            }
        }
    } else if use_local_onnx && recalled.len() > 1 {
        let docs: Vec<String> = recalled
            .iter()
            .map(|&(idx, _)| {
                let w = &candidates[idx];
                line_slices[w.start..w.end]
                    .iter()
                    .map(|b| strip_ansi_and_cr(&String::from_utf8_lossy(b)).into_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .take(900)
                    .collect()
            })
            .collect();
        if let Some(probs) = crate::rerank::score_docs_if_available(query, &docs) {
            rerank_label = "BM25+Ettin17M";
            let mut reranked: Vec<(usize, f64, f64)> = recalled
                .iter()
                .zip(probs)
                .map(|(&(idx, bm25), prob)| (idx, bm25, prob))
                .collect();
            reranked.sort_by(|a, b| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (idx, bm25, prob) in reranked.into_iter().take(top_k) {
                final_picks.push((idx, bm25, Some(prob)));
            }
        }
    }

    if final_picks.is_empty() {
        rerank_label = "BM25";
        for (idx, bm25) in recalled.into_iter().take(top_k) {
            final_picks.push((idx, bm25, None));
        }
    }

    let mode = rerank_label;
    let score_tag = if rerank_label == "BM25+Ettin17M" { "ettin" } else { "jev" };
    let mut out = format!(
        "Top {} match(es) [{mode}] for \"{}\" in {} ({num_lines} lines):\n",
        final_picks.len(),
        query,
        path.display()
    );
    for (idx, bm25, jev_p) in final_picks {
        let w = &candidates[idx];
        match jev_p {
            Some(p) => out.push_str(&format!(
                "\n── L{}-L{} ({score_tag}={:.2}, bm25={:.2}) ──\n",
                w.start + 1,
                w.end,
                p,
                bm25
            )),
            None => out.push_str(&format!(
                "\n── L{}-L{} (bm25={:.2}) ──\n",
                w.start + 1,
                w.end,
                bm25
            )),
        }
        for (offset, &raw_l) in line_slices[w.start..w.end].iter().enumerate() {
            let s = String::from_utf8_lossy(raw_l);
            let cleaned = strip_ansi_and_cr(&s);
            out.push_str(&format!("{:>5}: {}\n", w.start + offset + 1, cleaned));
        }
    }
    Ok(out)
}

fn tokenize_ascii(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.len() >= 2 {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_and_progress_cr() {
        let s = "\x1b[32mCompiling\x1b[0m foo\r\x1b[31merror[E0425]\x1b[0m: cannot find `bar`";
        assert_eq!(strip_ansi_and_cr(s), "error[E0425]: cannot find `bar`");
        // Fast path returns Borrowed when clean
        assert!(matches!(strip_ansi_and_cr("plain line"), Cow::Borrowed(_)));
    }

    #[test]
    fn distills_noisy_build_and_extracts_failing_tests() {
        let mut raw = String::new();
        for i in 1..=200 {
            raw.push_str(&format!("   Compiling crate_{i} v0.1.0\n"));
        }
        raw.push_str("error[E0308]: mismatched types\n  --> src/lib.rs:42:5\n");
        for i in 1..=100 {
            raw.push_str(&format!("test unit_{i} ... ok\n"));
        }
        raw.push_str("test solver::pressure_step ... FAILED\n");
        raw.push_str("test result: FAILED. 100 passed; 1 failed\n");

        let out = distill_text(&raw, Some("/tmp/test.log"));
        assert!(out.len() < raw.len() / 2);
        assert!(out.contains("failing tests (1)"));
        assert!(out.contains("solver::pressure_step"));
        assert!(out.contains("error[E0308]: mismatched types"));
        assert!(out.contains("200 build/compile lines"));
    }

    #[test]
    fn distills_git_diff_into_file_hunk_map() {
        let mut raw = String::new();
        for f in ["src/a.rs", "src/b.rs", "src/c.rs"] {
            raw.push_str(&format!(
                "diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -10,4 +10,5 @@ fn work()\n"
            ));
            for i in 0..40 {
                raw.push_str(&format!("+    let v{i} = {i};\n"));
            }
        }
        let out = distill_text(&raw, Some("/tmp/diff.log"));
        assert!(out.contains("git diff map (3 files, +120 / -0)"));
        assert!(out.contains("src/a.rs (+40/-0)"));
        assert!(out.len() < raw.len() / 2);
    }

    #[test]
    fn distills_ripgrep_output_grouped_by_file() {
        let mut raw = String::new();
        for i in 1..=50 {
            raw.push_str(&format!("src/alpha.rs:{i}:    let shader_val = {i};\n"));
        }
        for i in 1..=30 {
            raw.push_str(&format!("src/beta.rs:{i}:    let shader_val = {i};\n"));
        }
        let out = distill_text(&raw, Some("/tmp/rg.log"));
        assert!(out.contains("search hits grouped (80 matches across 2 files)"));
        assert!(out.contains("src/alpha.rs: 50 hit(s)"));
        assert!(out.len() < raw.len() / 2);
    }

    #[test]
    fn bm25_finds_needle_in_log() {
        let dir = std::env::temp_dir().join(format!("agy_jev_bm25_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let log = dir.join("build.log");
        let mut content = String::new();
        for i in 1..=300 {
            content.push_str(&format!("info step {i} ok\n"));
        }
        content.push_str("error: null pointer dereference in shader_pipeline.cpp:88\n");
        for i in 302..=600 {
            content.push_str(&format!("info step {i} ok\n"));
        }
        fs::write(&log, content).unwrap();
        let res = find_in_log(&log, "shader_pipeline dereference", 3).unwrap();
        assert!(res.contains("shader_pipeline.cpp:88"));
        assert!(res.contains("301:"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bm25_with_jev_reranks_semantically() {
        use crate::jev::{JevAnswer, JevResponse};
        struct RerankJev;
        impl JevAsker for RerankJev {
            fn ask(
                &self,
                state: &serde_json::Value,
                questions: &JevQuestions,
            ) -> Result<JevResponse, String> {
                let mut answers = BTreeMap::new();
                let wins = state["windows"].as_array().unwrap();
                for k in questions.keys() {
                    let hit = wins.iter().any(|w| {
                        w["id"].as_str() == Some(k.as_str())
                            && w["text"]
                                .as_str()
                                .unwrap_or("")
                                .contains("convergence diverged")
                    });
                    answers.insert(
                        k.clone(),
                        JevAnswer {
                            noul: Some(if hit { 0.96 } else { 0.04 }),
                        },
                    );
                }
                Ok(JevResponse {
                    model: Some("fake".into()),
                    answers,
                    usage: None,
                })
            }
        }
        let dir = std::env::temp_dir().join(format!("agy_jev_rerank_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let log = dir.join("sim.log");
        let mut content = String::new();
        for i in 1..=80 {
            content.push_str(&format!("solver step {i}: shader ok\n"));
        }
        content.push_str("solver step 81: shader convergence diverged at pressure=NaN\n");
        fs::write(&log, content).unwrap();
        let res = find_in_log_with_jev(&log, "solver shader failure", 1, Some(&RerankJev), 0.5)
            .unwrap();
        assert!(res.contains("[BM25+Jev]"));
        assert!(res.contains("convergence diverged"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_supports_zsh_syntax_on_macos() {
        let code = exec_and_distill("[[ 1 -eq 1 ]] && echo ok", None, 4096, None).unwrap();
        assert_eq!(code, 0);
    }

    #[test]
    fn strips_git_and_blender_progress_while_keeping_metrics_and_gtest_failures() {
        let mut raw = String::new();
        for pct in 1..=50 {
            raw.push_str(&format!("Receiving objects:  {pct}% ({pct}/50), 1.2 MiB | 10 MiB/s\n"));
            raw.push_str(&format!(
                "Fra:1 Mem:412.5M (Peak 512M) | Time:00:0{pct}.12 | Remaining:00:10.00 | Sample {pct}/128\n"
            ));
        }
        for i in 1..=30 {
            raw.push_str(&format!("[ RUN      ] MeshFx.BakeTest{i}\n"));
            raw.push_str(&format!("[       OK ] MeshFx.BakeTest{i} (12 ms)\n"));
        }
        raw.push_str("Archer baseline PSNR=31.42 dB SSIM=0.9612\n");
        raw.push_str("[  FAILED  ] MeshFx.BakeTest31 (44 ms)\n");
        raw.push_str("[  PASSED  ] 30 tests.\n");

        let out = distill_text(&raw, Some("/tmp/gpu.log"));
        assert!(!out.contains("Receiving objects:  10%"));
        assert!(!out.contains("Sample 10/128"));
        assert!(out.contains("PSNR=31.42 dB"), "must preserve PSNR metric: {out}");
        assert!(out.contains("[  FAILED  ] MeshFx.BakeTest31"));
        assert!(out.contains("60 passing tests") || out.contains("passing tests"));
    }

    #[test]
    fn acceptance_distills_ctest_ninja_and_godot_keeping_every_failure_hash_and_summary() {
        // 1. CTest (300 tests: 297 passed, 3 failed)
        let mut ctest = String::from("Test project /mnt/c/work/engine/build\n");
        for i in 1..=297 {
            ctest.push_str(&format!("        Start {i:>3}: unit_mesh_{i}\n"));
            ctest.push_str(&format!(
                "{i:>3}/300 Test #{i:>3}: unit_mesh_{i} ......................   Passed    0.05 sec\n"
            ));
        }
        ctest.push_str("298/300 Test #298: pyro_advect_nan ................***Failed    0.42 sec\n");
        ctest.push_str("299/300 Test #299: voxel_grid_bounds ..............***Timeout   5.00 sec\n");
        ctest.push_str("300/300 Test #300: mesh_stitch_seam ...............***Exception: SegFault  0.11 sec\n");
        ctest.push_str("99% tests passed, 3 tests failed out of 300\n");
        ctest.push_str("Total Test time (real) =  42.18 sec\n");
        ctest.push_str("The following tests FAILED:\n");
        ctest.push_str("\t298 - pyro_advect_nan (Failed)\n");
        ctest.push_str("\t299 - voxel_grid_bounds (Timeout)\n");
        ctest.push_str("\t300 - mesh_stitch_seam (SEGFAULT)\n");

        let out_ctest = distill_text(&ctest, Some("/tmp/ctest.log"));
        assert!(out_ctest.len() < ctest.len() / 5, "ctest must shrink heavily");
        assert!(!out_ctest.contains("unit_mesh_150"), "passing tests must be dropped");
        assert!(out_ctest.contains("pyro_advect_nan"));
        assert!(out_ctest.contains("voxel_grid_bounds"));
        assert!(out_ctest.contains("mesh_stitch_seam"));
        assert!(out_ctest.contains("99% tests passed, 3 tests failed out of 300"));
        assert!(out_ctest.contains("Total Test time (real) =  42.18 sec"));

        // 2. Ninja -j1 C++ build
        let mut ninja = String::new();
        for i in 1..=200 {
            ninja.push_str(&format!(
                "[{i}/200] Building CXX object src/module_{i}.cpp.o\n"
            ));
        }
        ninja.push_str("FAILED: src/solver.cpp.o\n");
        ninja.push_str("/mnt/c/work/src/solver.cpp:142:17: error: 'advect_flux' was not declared in this scope\n");
        ninja.push_str("ninja: build stopped: subcommand failed.\n");

        let out_ninja = distill_text(&ninja, Some("/tmp/ninja.log"));
        assert!(out_ninja.len() < ninja.len() / 4, "ninja must shrink heavily");
        assert!(!out_ninja.contains("[100/200] Building CXX"));
        assert!(out_ninja.contains("FAILED: src/solver.cpp.o"));
        assert!(out_ninja.contains("error: 'advect_flux' was not declared"));
        assert!(out_ninja.contains("ninja: build stopped: subcommand failed."));

        // 3. Godot headless test suite + prove log
        let mut godot = String::from("Godot Engine v4.3.stable.official.77dcf97d8\n");
        for i in 1..=200 {
            godot.push_str(&format!("PASS: test_scene_{i} (12 ms)\n"));
        }
        godot.push_str("SCRIPT ERROR: Invalid get index 'velocity' (on base: 'null instance')\n");
        godot.push_str("ERROR: Condition \"!body\" is true. Returning: ERR_INVALID_PARAMETER\n");
        godot.push_str("FAIL: boss_ai_phase2 expected state=ALERT got IDLE\n");
        godot.push_str("PROVE frame_hash=0x9f4a-2c1e-88ab checks=203 fails=3 rc=1 elapsed=1840ms\n");

        let out_godot = distill_text(&godot, Some("/tmp/godot.log"));
        assert!(out_godot.len() < godot.len() / 4, "godot log must shrink heavily");
        assert!(!out_godot.contains("PASS: test_scene_100"));
        assert!(out_godot.contains("SCRIPT ERROR: Invalid get index 'velocity'"));
        assert!(out_godot.contains("ERROR: Condition \"!body\" is true"));
        assert!(out_godot.contains("FAIL: boss_ai_phase2"));
        assert!(out_godot.contains("checks=203 fails=3 rc=1"));
        assert!(out_godot.contains("0x9f4a-2c1e-88ab"));
    }
}
