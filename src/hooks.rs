use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::anchors::write_anchors_artifact;
use crate::compact::{compact_with_mode, CompactOptions};
use crate::config::{plugin_data_dir, Config};
use crate::jev::JevClient;
use crate::metrics::{now_unix, prune_old_cache, record, MetricEvent};
use crate::narrow::suggest_read_range;
use crate::scorer::ScorerMode;
use crate::transcript::{parse_agy_transcript, read_latest_usage, read_recent_user_prompts};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookInput {
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    transcript_path: String,
    #[serde(default)]
    artifact_directory_path: String,
    #[serde(default)]
    last_user_input: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    step_idx: usize,
    #[serde(default)]
    error: String,
    #[serde(default)]
    tool_call: Option<HookToolCall>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReadRecord {
    path: String,
    start_line: usize,
    end_line: usize,
    mtime_secs: u64,
    file_len: u64,
    step_idx: usize,
    #[serde(default)]
    warned_once: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ConversationHookState {
    last_triggered_tokens: usize,
    last_triggered_step: usize,
    anchors_path: String,
    #[serde(default)]
    last_failed_cmd: String,
    #[serde(default)]
    consecutive_failures: usize,
    #[serde(default)]
    recent_reads: Vec<ReadRecord>,
}

/// Entrypoint for `tokencrunch hook`. Always fails open and outputs valid JSON on stdout.
pub fn run_hook() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() || input.trim().is_empty() {
        println!("{{}}");
        return;
    }

    let Ok(payload) = serde_json::from_str::<HookInput>(&input) else {
        println!("{{}}");
        return;
    };

    let cwd_path = (!payload.cwd.is_empty()).then(|| PathBuf::from(&payload.cwd));
    let config = Config::load(cwd_path.as_deref());

    if !config.is_active_for_session(Some(&payload.conversation_id)) {
        let noop = if payload.hook_event_name == "PreToolUse" {
            r#"{"decision":"allow"}"#
        } else {
            "{}"
        };
        println!("{noop}");
        return;
    }

    let out = match payload.hook_event_name.as_str() {
        "PreToolUse" => handle_pre_tool_use(&payload, &config),
        "PostToolUse" => handle_post_tool_use(&payload, &config),
        "PostInvocation" => handle_post_invocation(&payload, &config),
        _ => json!({}),
    };

    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
}

#[derive(Debug, Deserialize)]
struct ClaudeHookInput {
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    transcript_path: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    tool_response: Value,
}

/// Entrypoint for `tokencrunch claude-hook` (Claude Code PreToolUse / PostToolUse JSON protocol).
pub fn run_claude_hook() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() || input.trim().is_empty() {
        println!("{{}}");
        return;
    }
    let Ok(payload) = serde_json::from_str::<ClaudeHookInput>(&input) else {
        println!("{{}}");
        return;
    };
    let cwd_path = (!payload.cwd.is_empty()).then(|| PathBuf::from(&payload.cwd));
    let config = Config::load(cwd_path.as_deref());
    if !config.is_active_for_session(Some(&payload.session_id)) {
        println!("{{}}");
        return;
    }

    let out = match payload.hook_event_name.as_str() {
        "PreToolUse" => handle_claude_pre_tool_use(&payload, &config),
        "PostToolUse" => handle_claude_post_tool_use(&payload, &config),
        _ => json!({}),
    };
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
}

fn handle_claude_pre_tool_use(payload: &ClaudeHookInput, config: &Config) -> Value {
    match payload.tool_name.as_str() {
        "Bash" | "shell" | "exec_command" => {
            let cmd_key = if payload.tool_input.get("command").is_some() {
                "command"
            } else if payload.tool_input.get("cmd").is_some() {
                "cmd"
            } else {
                return json!({});
            };
            let Some(cmd) = payload.tool_input.get(cmd_key).and_then(|v| v.as_str()) else {
                return json!({});
            };
            // Loop guard check
            if config.enable_loop_guard && !payload.session_id.is_empty() {
                let norm = normalize_command_for_loop(cmd);
                let sf = state_path(&payload.session_id);
                let mut st = load_state(&sf);
                if !norm.is_empty()
                    && st.last_failed_cmd == norm
                    && st.consecutive_failures >= config.loop_guard_max_failures
                {
                    let count = st.consecutive_failures;
                    st.consecutive_failures = 0;
                    save_state(&sf, &st);
                    return json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "deny",
                            "permissionDecisionReason": format!(
                                "tokencrunch loop guard: `{}` failed {}x in a row with no edits. Inspect the error or edit code first.",
                                norm.chars().take(120).collect::<String>(),
                                count
                            )
                        }
                    });
                }
            }
            if !config.enable_cmd_distill
                || should_skip_cmd_wrap(cmd)
                || config
                    .extra_skip_commands
                    .iter()
                    .any(|p| !p.is_empty() && cmd.contains(p.as_str()))
            {
                return json!({});
            }
            let Ok(exe) = std::env::current_exe() else {
                return json!({});
            };
            let spill = plugin_data_dir()
                .join("cmd-logs")
                .join(format!("{}-{}.log", payload.session_id, now_unix()));
            let mut updated = payload.tool_input.clone();
            if let Some(obj) = updated.as_object_mut() {
                let wrapped = format!(
                    "{} exec --spill {} --min-bytes {} --conv {} -- {}",
                    shell_quote(&exe.display().to_string()),
                    shell_quote(&spill.display().to_string()),
                    config.cmd_distill_min_bytes,
                    shell_quote(&payload.session_id),
                    shell_quote(cmd)
                );
                obj.insert(cmd_key.to_string(), Value::String(wrapped));
            }
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "updatedInput": updated
                }
            })
        }
        "Read" if config.enable_read_narrow => {
            if payload.tool_input.get("offset").is_some()
                || payload.tool_input.get("limit").is_some()
            {
                return json!({});
            }
            let Some(path_str) = payload.tool_input.get("file_path").and_then(|v| v.as_str())
            else {
                return json!({});
            };
            if payload.transcript_path.is_empty() {
                return json!({});
            }
            let task = read_claude_recent_prompt(Path::new(&payload.transcript_path));
            if task.is_empty() {
                return json!({});
            }
            let client = config.api_key.as_ref().map(|api_key| {
                JevClient::new(
                    api_key.clone(),
                    Some(config.model.clone()),
                    Some(config.base_url.clone()),
                )
                .with_timeout(Duration::from_millis(3500))
            });
            let asker: Option<&dyn crate::jev::JevAsker> =
                client.as_ref().map(|c| c as &dyn crate::jev::JevAsker);
            if let Ok(Some(sug)) = suggest_read_range(
                Path::new(path_str),
                &task,
                asker,
                config.read_narrow_min_lines,
                config.read_narrow_max_keep_ratio,
                config.keep_threshold,
            ) {
                let mut updated = payload.tool_input.clone();
                if let Some(obj) = updated.as_object_mut() {
                    obj.insert("offset".to_string(), json!(sug.start_line));
                    obj.insert(
                        "limit".to_string(),
                        json!(sug.end_line.saturating_sub(sug.start_line) + 1),
                    );
                }
                return json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "allow",
                        "updatedInput": updated
                    }
                });
            }
            json!({})
        }
        _ => json!({}),
    }
}

fn read_claude_recent_prompt(path: &Path) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let Ok(meta) = f.metadata() else {
        return String::new();
    };
    let seek_pos = meta.len().saturating_sub(131_072);
    if f.seek(SeekFrom::Start(seek_pos)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        if !line.contains("\"type\":\"user\"") && !line.contains("\"type\": \"user\"") {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if v.get("type").and_then(|t| t.as_str()) == Some("user") {
                if let Some(s) = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                {
                    if !s.trim().is_empty() {
                        return s.trim().to_string();
                    }
                }
            }
        }
    }
    String::new()
}

fn handle_claude_post_tool_use(payload: &ClaudeHookInput, config: &Config) -> Value {
    if !config.enable_loop_guard || payload.session_id.is_empty() {
        return json!({});
    }
    let sf = state_path(&payload.session_id);
    let mut st = load_state(&sf);
    match payload.tool_name.as_str() {
        "Edit" | "Write" | "apply_patch" => {
            if st.consecutive_failures > 0 || !st.last_failed_cmd.is_empty() {
                st.last_failed_cmd.clear();
                st.consecutive_failures = 0;
                save_state(&sf, &st);
            }
        }
        "Bash" | "shell" | "exec_command" => {
            let cmd_opt = payload
                .tool_input
                .get("command")
                .or_else(|| payload.tool_input.get("cmd"))
                .and_then(|v| v.as_str());
            if let Some(cmd) = cmd_opt {
                let norm = normalize_command_for_loop(cmd);
                let is_err = payload
                    .tool_response
                    .get("interrupted")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || payload
                        .tool_response
                        .get("stderr")
                        .and_then(|v| v.as_str())
                        .map(|s| s.contains("error") || s.contains("FAILED"))
                        .unwrap_or(false);
                if is_err {
                    if st.last_failed_cmd == norm {
                        st.consecutive_failures += 1;
                    } else {
                        st.last_failed_cmd = norm;
                        st.consecutive_failures = 1;
                    }
                    save_state(&sf, &st);
                } else if st.consecutive_failures > 0 {
                    st.last_failed_cmd.clear();
                    st.consecutive_failures = 0;
                    save_state(&sf, &st);
                }
            }
        }
        _ => {}
    }
    json!({})
}

fn handle_pre_tool_use(payload: &HookInput, config: &Config) -> Value {
    let Some(ref tc) = payload.tool_call else {
        return json!({ "decision": "allow" });
    };

    match tc.name.as_str() {
        "run_command" => handle_pre_run_command(payload, tc, config),
        "read_file" if config.enable_read_narrow || config.enable_repeat_read_guard => {
            handle_pre_read_file(payload, tc, config)
        }
        _ => json!({ "decision": "allow" }),
    }
}

fn normalize_command_for_loop(cmd: &str) -> String {
    let trimmed = cmd.trim();
    // Unwrap our own `... exec ... -- '<orig>'` wrapper when PostToolUse reports rewritten args
    let inner = if trimmed.contains("tokencrunch") || trimmed.contains("agy-jev-compact") {
        if let Some((_, after)) = trimmed.rsplit_once(" -- ") {
            let unq = after.trim();
            if unq.starts_with('\'') && unq.ends_with('\'') && unq.len() >= 2 {
                &unq[1..unq.len() - 1]
            } else {
                unq
            }
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    inner.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn handle_post_tool_use(payload: &HookInput, config: &Config) -> Value {
    if (!config.enable_loop_guard && !config.enable_repeat_read_guard)
        || payload.conversation_id.is_empty()
    {
        return json!({});
    }
    let Some(ref tc) = payload.tool_call else {
        return json!({});
    };
    let state_file = state_path(&payload.conversation_id);
    let mut state = load_state(&state_file);

    match tc.name.as_str() {
        "edit_file" | "write_file" => {
            let mut dirty = false;
            if state.consecutive_failures > 0 || !state.last_failed_cmd.is_empty() {
                state.last_failed_cmd.clear();
                state.consecutive_failures = 0;
                dirty = true;
            }
            if let Some(p) = tc
                .args
                .get("Path")
                .or_else(|| tc.args.get("path"))
                .or_else(|| tc.args.get("file_path"))
                .and_then(|v| v.as_str())
            {
                let before = state.recent_reads.len();
                state.recent_reads.retain(|r| r.path != p);
                if state.recent_reads.len() != before {
                    dirty = true;
                }
            }
            if dirty {
                save_state(&state_file, &state);
            }
        }
        "run_command" => {
            if let Some(cmd) = tc.args.get("CommandLine").and_then(|v| v.as_str()) {
                let norm = normalize_command_for_loop(cmd);
                if payload.error.trim().is_empty() {
                    if state.consecutive_failures > 0 {
                        state.last_failed_cmd.clear();
                        state.consecutive_failures = 0;
                        save_state(&state_file, &state);
                    }
                } else {
                    if state.last_failed_cmd == norm {
                        state.consecutive_failures += 1;
                    } else {
                        state.last_failed_cmd = norm;
                        state.consecutive_failures = 1;
                    }
                    save_state(&state_file, &state);
                }
            }
        }
        _ => {}
    }

    json!({})
}

fn handle_pre_run_command(payload: &HookInput, tc: &HookToolCall, config: &Config) -> Value {
    let allow = || json!({ "decision": "allow" });

    let Some(cmd) = tc.args.get("CommandLine").and_then(|v| v.as_str()) else {
        return allow();
    };

    // Retry-loop breaker: stop burning tokens on 3rd+ identical failing command with no edits
    if config.enable_loop_guard && !payload.conversation_id.is_empty() {
        let norm = normalize_command_for_loop(cmd);
        let state_file = state_path(&payload.conversation_id);
        let mut state = load_state(&state_file);
        if !norm.is_empty()
            && state.last_failed_cmd == norm
            && state.consecutive_failures >= config.loop_guard_max_failures
        {
            let count = state.consecutive_failures;
            // Reset so an explicit user-directed retry isn't permanently blocked
            state.consecutive_failures = 0;
            save_state(&state_file, &state);
            return json!({
                "decision": "deny",
                "reason": format!(
                    "tokencrunch loop guard: `{}` already failed {}x in a row with no file edits in between. Inspect the error or edit code before retrying.",
                    norm.chars().take(120).collect::<String>(),
                    count
                )
            });
        }
    }

    if !config.enable_cmd_distill {
        return allow();
    }

    // Optionally skip unsandboxed commands when `distillBypassSandbox: false`
    if !config.distill_bypass_sandbox
        && tc
            .args
            .get("BypassSandbox")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return allow();
    }
    // Never wrap long-running daemons
    if tc
        .args
        .get("IsDaemon")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return allow();
    }

    if should_skip_cmd_wrap(cmd)
        || config
            .extra_skip_commands
            .iter()
            .any(|p| !p.is_empty() && cmd.contains(p.as_str()))
    {
        return allow();
    }

    let Ok(exe) = std::env::current_exe() else {
        return allow();
    };
    let (sandbox_exe, spill_dir) = if !payload.artifact_directory_path.is_empty() {
        let art = PathBuf::from(&payload.artifact_directory_path);
        let staged = art.join("scratch/bin/tokencrunch");
        let bin = stage_binary_for_sandbox(&exe, &staged).unwrap_or(exe);
        (bin, art.join("scratch/cmd-logs"))
    } else {
        let staged = PathBuf::from("/tmp/tokencrunch-bin/tokencrunch");
        let bin = stage_binary_for_sandbox(&exe, &staged).unwrap_or(exe);
        (bin, PathBuf::from("/tmp/tokencrunch/cmd-logs"))
    };
    let spill_file = spill_dir.join(format!("step-{}.log", payload.step_idx));

    let wrapped = if payload.conversation_id.is_empty() {
        format!(
            "{} exec --spill {} --min-bytes {} -- {}",
            shell_quote(&sandbox_exe.display().to_string()),
            shell_quote(&spill_file.display().to_string()),
            config.cmd_distill_min_bytes,
            shell_quote(cmd)
        )
    } else {
        format!(
            "{} exec --spill {} --min-bytes {} --conv {} -- {}",
            shell_quote(&sandbox_exe.display().to_string()),
            shell_quote(&spill_file.display().to_string()),
            config.cmd_distill_min_bytes,
            shell_quote(&payload.conversation_id),
            shell_quote(cmd)
        )
    };

    json!({
        "decision": "allow",
        "overwrite": {
            "CommandLine": wrapped
        }
    })
}

/// Stages our binary inside a sandbox-executable path (like `<artifactDir>/scratch/bin/`)
/// once per session so sandboxed `run_command` can execute it with zero permission errors.
/// Uses O(1) zero-copy `hard_link` first, falling back to atomic copy across filesystems.
fn stage_binary_for_sandbox(src: &Path, dst: &Path) -> Option<PathBuf> {
    let src_meta = fs::metadata(src).ok()?;
    if let Ok(dst_meta) = fs::metadata(dst) {
        if dst_meta.len() == src_meta.len() && dst_meta.modified().ok() == src_meta.modified().ok()
        {
            return Some(dst.to_path_buf());
        }
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    if fs::hard_link(src, &tmp).is_err() {
        fs::copy(src, &tmp).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
    }
    fs::rename(&tmp, dst).ok()?;
    Some(dst.to_path_buf())
}

fn should_skip_cmd_wrap(cmd: &str) -> bool {
    let t = cmd.trim();
    if t.is_empty() || t.len() < 4 {
        return true;
    }
    // Already wrapped or invoking our own CLI
    if t.contains("tokencrunch") || t.contains("agy-jev-compact") {
        return true;
    }
    // Skip heredocs or commands that explicitly bound/format their own output
    if t.contains("<<")
        || t.contains("--json")
        || t.contains("--output-format json")
        || t.contains("| jq")
        || t.contains("| head")
        || t.contains("| tail")
        || t.contains("| wc")
    {
        return true;
    }
    let parts: Vec<&str> = t.split_whitespace().collect();
    let first_word = parts.first().copied().unwrap_or("");
    if matches!(
        first_word,
        "pwd"
            | "true"
            | "false"
            | "date"
            | "whoami"
            | "which"
            | "cd"
            | "mkdir"
            | "rm"
            | "mv"
            | "cp"
            | "touch"
            | "chmod"
            | "less"
            | "more"
            | "vim"
            | "nvim"
            | "nano"
            | "top"
            | "htop"
            | "watch"
            | "ssh"
    ) {
        return true;
    }
    if first_word == "echo" && !t.contains('|') && !t.contains(';') && !t.contains("&&") {
        return true;
    }
    // Skip tiny git inspection commands (keep git diff / git log wrapped)
    if first_word == "git" {
        if let Some(&sub) = parts.get(1) {
            if matches!(sub, "status" | "branch" | "rev-parse" | "add" | "commit" | "checkout" | "switch" | "init") {
                return true;
            }
        }
    }
    false
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn handle_pre_read_file(payload: &HookInput, tc: &HookToolCall, config: &Config) -> Value {
    let allow = || json!({ "decision": "allow" });

    let Some(path_str) = tc.args.get("Path").and_then(|v| v.as_str()) else {
        return allow();
    };
    let req_start = tc
        .args
        .get("StartLine")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(0);
    let req_end = tc
        .args
        .get("EndLine")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(usize::MAX);

    // Unchanged Repeat-Read Guard (deadlock-proof: blocks once, lets immediate retry through)
    if config.enable_repeat_read_guard && !payload.conversation_id.is_empty() {
        let user_lower = payload.last_user_input.to_ascii_lowercase();
        let explicit_reread = user_lower.contains("re-read")
            || user_lower.contains("reread")
            || user_lower.contains("read again")
            || user_lower.contains("fresh read");
        if !explicit_reread {
            if let Ok(meta) = fs::metadata(path_str) {
                if meta.is_file() && meta.len() >= 3_072 {
                    let mtime_secs = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let file_len = meta.len();
                    let state_file = state_path(&payload.conversation_id);
                    let mut state = load_state(&state_file);

                    let mut matched_idx: Option<usize> = None;
                    for (idx, r) in state.recent_reads.iter().enumerate() {
                        if r.path == path_str
                            && r.mtime_secs == mtime_secs
                            && r.file_len == file_len
                            && payload.step_idx.saturating_sub(r.step_idx)
                                <= config.repeat_read_window_steps
                            && r.start_line <= req_start
                            && r.end_line >= req_end
                        {
                            matched_idx = Some(idx);
                            break;
                        }
                    }

                    if let Some(mi) = matched_idx {
                        if !state.recent_reads[mi].warned_once {
                            let prev_step = state.recent_reads[mi].step_idx;
                            state.recent_reads[mi].warned_once = true;
                            save_state(&state_file, &state);
                            let est_tok = ((file_len as usize) / 4).min(12_000);
                            record(
                                &payload.conversation_id,
                                &MetricEvent::RepeatReadBlocked {
                                    ts: now_unix(),
                                    est_tokens_saved: est_tok,
                                },
                            );
                            let range_str = if req_start == 0 && req_end == usize::MAX {
                                "full file".to_string()
                            } else {
                                format!("L{req_start}-L{req_end}")
                            };
                            return json!({
                                "decision": "deny",
                                "reason": format!(
                                    "tokencrunch repeat-read guard: `{path_str}` ({range_str}) was already read at step {prev_step} and is unchanged on disk (mtime/size identical). Reuse those lines from context, or call read_file once more if you genuinely need a fresh copy."
                                )
                            });
                        } else {
                            // Immediate retry allowed -> reset warned_once and update step
                            state.recent_reads[mi].warned_once = false;
                            state.recent_reads[mi].step_idx = payload.step_idx;
                            save_state(&state_file, &state);
                        }
                    } else {
                        state.recent_reads.push(ReadRecord {
                            path: path_str.to_string(),
                            start_line: req_start,
                            end_line: req_end,
                            mtime_secs,
                            file_len,
                            step_idx: payload.step_idx,
                            warned_once: false,
                        });
                        if state.recent_reads.len() > 48 {
                            let drop_n = state.recent_reads.len() - 48;
                            state.recent_reads.drain(0..drop_n);
                        }
                        save_state(&state_file, &state);
                    }
                }
            }
        }
    }

    // Move 2 narrowing only acts on un-ranged full-file reads
    if !config.enable_read_narrow
        || tc.args.get("StartLine").is_some()
        || tc.args.get("EndLine").is_some()
        || tc.args.get("ByteOffset").is_some()
    {
        return allow();
    }
    let task = if payload.last_user_input.trim().len() < 60 && !payload.transcript_path.is_empty() {
        let recent = read_recent_user_prompts(Path::new(&payload.transcript_path), 3);
        if recent.is_empty() {
            payload.last_user_input.clone()
        } else {
            recent.join("\n")
        }
    } else {
        payload.last_user_input.clone()
    };
    if task.trim().is_empty() {
        return allow();
    }

    // Tight timeout (3.5s) so PreToolUse never feels sluggish; local symbol fast path works even without an API key
    let client = config.api_key.as_ref().map(|api_key| {
        JevClient::new(
            api_key.clone(),
            Some(config.model.clone()),
            Some(config.base_url.clone()),
        )
        .with_timeout(Duration::from_millis(3500))
    });
    let asker: Option<&dyn crate::jev::JevAsker> = client.as_ref().map(|c| c as &dyn crate::jev::JevAsker);

    match suggest_read_range(
        Path::new(path_str),
        &task,
        asker,
        config.read_narrow_min_lines,
        config.read_narrow_max_keep_ratio,
        config.keep_threshold,
    ) {
        Ok(Some(sug)) => {
            let kept_lines = sug.end_line.saturating_sub(sug.start_line) + 1;
            let saved_lines = sug.total_lines.saturating_sub(kept_lines);
            // Rough ~10 tokens/line saved estimate for code
            record(
                &payload.conversation_id,
                &MetricEvent::ReadNarrow {
                    ts: now_unix(),
                    total_lines: sug.total_lines,
                    kept_lines,
                    est_tokens_saved: saved_lines * 10,
                },
            );
            json!({
                "decision": "allow",
                "overwrite": {
                    "StartLine": sug.start_line,
                    "EndLine": sug.end_line
                }
            })
        }
        _ => allow(),
    }
}

fn handle_post_invocation(payload: &HookInput, config: &Config) -> Value {
    if !config.enable_auto_anchor || payload.transcript_path.is_empty() {
        return json!({});
    }

    // O(1) tail-byte scan: ~1-2ms regardless of transcript size
    let transcript_path = Path::new(&payload.transcript_path);
    let Some(usage) = read_latest_usage(transcript_path) else {
        return json!({});
    };

    if usage.total_context_tokens < config.compact_at_tokens {
        return json!({});
    }

    let state_file = state_path(&payload.conversation_id);
    let mut state = load_state(&state_file);

    // If a native /compact dropped context below threshold earlier, reset trigger watermark
    if usage.total_context_tokens < state.last_triggered_tokens {
        state.last_triggered_tokens = 0;
    }

    if state.last_triggered_tokens > 0
        && usage.total_context_tokens < state.last_triggered_tokens + config.renotify_step_tokens
    {
        return json!({});
    }

    let Ok(messages) = parse_agy_transcript(transcript_path, Some(&payload.conversation_id)) else {
        return json!({});
    };

    let client = config.api_key.as_ref().map(|api_key| {
        JevClient::new(
            api_key.clone(),
            Some(config.model.clone()),
            Some(config.base_url.clone()),
        )
    });
    let asker: Option<&dyn crate::jev::JevAsker> =
        client.as_ref().map(|c| c as &dyn crate::jev::JevAsker);
    let mode = ScorerMode::parse_str(&config.scorer_mode);
    let opts = CompactOptions {
        goal: String::new(),
        keep_threshold: config.keep_threshold,
        preserve_recent_messages: config.preserve_recent_messages,
        max_state_tokens: config.max_state_tokens,
        max_request_tokens: config.max_request_tokens,
        truncate_head_chars: config.truncate_head_chars,
    };

    let Ok(result) = compact_with_mode(&messages, asker, &opts, mode) else {
        return json!({});
    };

    if result.stats.reduction_ratio() < config.min_reduction_ratio {
        // Still advance watermark so we don't re-call Jev on every single turn
        state.last_triggered_tokens = usage.total_context_tokens;
        state.last_triggered_step = usage.step_index;
        save_state(&state_file, &state);
        return json!({});
    }

    let anchors_path = if !payload.artifact_directory_path.is_empty() {
        PathBuf::from(&payload.artifact_directory_path).join("jev-anchors.md")
    } else {
        plugin_data_dir()
            .join("anchors")
            .join(format!("{}.md", payload.conversation_id))
    };

    if write_anchors_artifact(&result, &messages, &anchors_path, usage.total_context_tokens)
        .is_err()
    {
        return json!({});
    }

    state.last_triggered_tokens = usage.total_context_tokens;
    state.last_triggered_step = usage.step_index;
    state.anchors_path = anchors_path.display().to_string();
    save_state(&state_file, &state);

    let pct = (result.stats.reduction_ratio() * 100.0).round() as usize;
    record(
        &payload.conversation_id,
        &MetricEvent::JevAnchor {
            ts: now_unix(),
            calls: result.stats.calls,
            reduction_pct: pct,
            ms: result.stats.ms,
        },
    );
    // Opportunistic 7-day GC off the hot path
    prune_old_cache(7 * 24 * 3600);
    let tok_k = usage.total_context_tokens / 1000;
    let compact_cmd = format!(
        "/compact Preserve all verbatim findings, file paths, commands, and errors from {}",
        anchors_path.display()
    );

    if config.auto_compact_inject {
        return json!({
            "injectSteps": [
                { "userMessage": compact_cmd }
            ]
        });
    }

    // 0-token inline user banner (`systemMessage: ""` means the model reads NOTHING extra!)
    let banner = format!(
        "**tokencrunch** · Context reached ~{tok_k}k tokens. Jev scored {} tool calls in {}ms ({pct}% bloat: {} kept verbatim, {} truncated, {} dropped) and saved verbatim anchors to `{}`.\n\nRun in-place without leaving this session:\n```\n{compact_cmd}\n```",
        result.stats.calls,
        result.stats.ms,
        result.stats.kept,
        result.stats.results_dropped,
        result.stats.calls_dropped,
        anchors_path.display()
    );

    json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": "",
                    "metadata": {
                        "user_markdown": banner
                    }
                }
            }
        ]
    })
}

fn state_path(conversation_id: &str) -> PathBuf {
    let cid = if conversation_id.is_empty() {
        "default"
    } else {
        conversation_id
    };
    plugin_data_dir().join("state").join(format!("{cid}.json"))
}

fn load_state(path: &Path) -> ConversationHookState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, state: &ConversationHookState) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(state) {
        let _ = fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_unsandboxed_and_trivial_commands() {
        assert!(should_skip_cmd_wrap("pwd"));
        assert!(should_skip_cmd_wrap("tokencrunch find a.log foo"));
        assert!(should_skip_cmd_wrap("cat <<EOF\nhi\nEOF"));
        assert!(!should_skip_cmd_wrap("cargo test --all"));
        assert!(!should_skip_cmd_wrap("git diff HEAD~3"));

        // Verify distillBypassSandbox controls wrapping of BypassSandbox: true calls
        let make_bypass = || HookInput {
            hook_event_name: "PreToolUse".into(),
            conversation_id: "c-bypass".into(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: String::new(),
            cwd: String::new(),
            step_idx: 9,
            error: String::new(),
            tool_call: Some(HookToolCall {
                name: "run_command".into(),
                args: json!({"CommandLine": "git fetch origin", "BypassSandbox": true}),
            }),
        };
        let mut cfg = Config::default();
        assert!(cfg.distill_bypass_sandbox);
        let wrapped = handle_pre_tool_use(&make_bypass(), &cfg);
        assert!(wrapped.get("overwrite").is_some(), "BypassSandbox should wrap by default");

        cfg.distill_bypass_sandbox = false;
        let skipped = handle_pre_tool_use(&make_bypass(), &cfg);
        assert!(skipped.get("overwrite").is_none(), "BypassSandbox should skip when disabled");
    }

    #[test]
    fn quotes_shell_safely() {
        assert_eq!(shell_quote("echo 'hi'"), "'echo '\\''hi'\\'''");
    }

    #[test]
    fn loop_guard_blocks_third_identical_failure_and_resets_on_edit() {
        let cid = format!("test-loop-guard-{}", std::process::id());
        let sf = state_path(&cid);
        let _ = fs::remove_file(&sf);
        let cfg = Config {
            enable_cmd_distill: false,
            enable_loop_guard: true,
            loop_guard_max_failures: 2,
            ..Default::default()
        };

        let make_run = |err: &str| HookInput {
            hook_event_name: String::new(),
            conversation_id: cid.clone(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: String::new(),
            cwd: String::new(),
            step_idx: 1,
            error: err.to_string(),
            tool_call: Some(HookToolCall {
                name: "run_command".into(),
                args: json!({"CommandLine": "cargo test"}),
            }),
        };

        // Fail twice
        handle_post_tool_use(&make_run("exit status 1"), &cfg);
        handle_post_tool_use(&make_run("exit status 1"), &cfg);

        // 3rd identical attempt should be denied
        let pre = handle_pre_tool_use(&make_run(""), &cfg);
        assert_eq!(pre["decision"], "deny");

        // Fail twice again, then edit_file resets streak
        handle_post_tool_use(&make_run("exit status 1"), &cfg);
        handle_post_tool_use(&make_run("exit status 1"), &cfg);
        let edit_ev = HookInput {
            hook_event_name: "PostToolUse".into(),
            conversation_id: cid.clone(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: String::new(),
            cwd: String::new(),
            step_idx: 2,
            error: String::new(),
            tool_call: Some(HookToolCall {
                name: "edit_file".into(),
                args: json!({"Path": "src/lib.rs"}),
            }),
        };
        handle_post_tool_use(&edit_ev, &cfg);
        let pre_after_edit = handle_pre_tool_use(&make_run(""), &cfg);
        assert_eq!(pre_after_edit["decision"], "allow");
        let _ = fs::remove_file(&sf);
    }

    #[test]
    fn repeat_read_guard_blocks_once_allows_retry_and_resets_on_edit() {
        let cid = format!("test-repeat-read-{}", std::process::id());
        let sf = state_path(&cid);
        let _ = fs::remove_file(&sf);
        let tmp_file = std::env::temp_dir().join(format!("tc_rr_{}.rs", std::process::id()));
        fs::write(&tmp_file, "fn line() {}\n".repeat(400)).unwrap();

        let cfg = Config {
            enable_read_narrow: false,
            enable_repeat_read_guard: true,
            repeat_read_window_steps: 25,
            ..Default::default()
        };
        let make_read = |step: usize| HookInput {
            hook_event_name: "PreToolUse".into(),
            conversation_id: cid.clone(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: "inspect code".into(),
            cwd: String::new(),
            step_idx: step,
            error: String::new(),
            tool_call: Some(HookToolCall {
                name: "read_file".into(),
                args: json!({"Path": tmp_file.display().to_string(), "StartLine": 1, "EndLine": 100}),
            }),
        };

        // 1st read allowed & recorded
        assert_eq!(handle_pre_tool_use(&make_read(10), &cfg)["decision"], "allow");
        // 2nd unchanged read denied once
        let second = handle_pre_tool_use(&make_read(14), &cfg);
        assert_eq!(second["decision"], "deny");
        assert!(second["reason"].as_str().unwrap().contains("repeat-read guard"));
        // 3rd immediate retry allowed (deadlock-proof)
        assert_eq!(handle_pre_tool_use(&make_read(15), &cfg)["decision"], "allow");

        // Edit invalidates cache -> next read allowed without denying
        let edit = HookInput {
            hook_event_name: "PostToolUse".into(),
            conversation_id: cid.clone(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: String::new(),
            cwd: String::new(),
            step_idx: 16,
            error: String::new(),
            tool_call: Some(HookToolCall {
                name: "edit_file".into(),
                args: json!({"Path": tmp_file.display().to_string()}),
            }),
        };
        handle_post_tool_use(&edit, &cfg);
        assert_eq!(handle_pre_tool_use(&make_read(17), &cfg)["decision"], "allow");

        let _ = fs::remove_file(&sf);
        let _ = fs::remove_file(&tmp_file);
    }
}
