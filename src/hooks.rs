use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::anchors::write_anchors_artifact;
use crate::compact::{compact_with_mode, CompactOptions};
use crate::config::{
    format_path_for_posix_shell, normalize_path_key, plugin_data_dir, resolve_fs_path, Config,
};
use crate::jev::JevClient;
use crate::metrics::{now_unix, prune_old_cache, record, MetricEvent};
use crate::narrow::{fnv1a64_bytes, suggest_read_range};
use crate::scorer::ScorerMode;
use crate::transcript::{parse_agy_transcript, read_latest_usage, read_recent_user_prompts};

static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    agent_id: String,
    #[serde(default)]
    is_subagent: bool,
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
    #[serde(default)]
    content_hash: u64,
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
    step_counter: usize,
    #[serde(default)]
    last_failed_cmd: String,
    #[serde(default)]
    last_failed_output_hash: u64,
    #[serde(default)]
    consecutive_failures: usize,
    #[serde(default)]
    recent_reads: Vec<ReadRecord>,
    #[serde(default)]
    recently_edited_paths: Vec<String>,
    #[serde(default)]
    last_distilled_cmd: String,
    #[serde(default)]
    last_distilled_spill: String,
    #[serde(default)]
    last_distilled_step: usize,
}

/// Entrypoint for `tokencrunch hook`. Always fails open and outputs valid JSON on stdout.
pub fn run_hook() {
    let res = std::panic::catch_unwind(run_hook_inner);
    if res.is_err() {
        println!("{{}}");
    }
}

fn run_hook_inner() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() || input.trim().is_empty() {
        println!("{{}}");
        return;
    }

    let Ok(payload) = serde_json::from_str::<HookInput>(&input) else {
        println!("{{}}");
        return;
    };

    let cwd_path = (!payload.cwd.is_empty()).then(|| resolve_fs_path(&payload.cwd));
    let agent_id = (!payload.agent_id.is_empty()).then_some(payload.agent_id.as_str());
    let config = Config::load_for_agent(cwd_path.as_deref(), agent_id, payload.is_subagent);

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

#[derive(Debug, Default, Deserialize)]
pub struct ClaudeHookInput {
    #[serde(default)]
    pub hook_event_name: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub transcript_path: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub tool_response: Value,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub subagent_id: String,
    #[serde(default)]
    pub parent_session_id: String,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default)]
    pub agent_role: String,
}

impl ClaudeHookInput {
    fn resolved_agent_id(&self) -> Option<String> {
        if !self.subagent_id.trim().is_empty() {
            return Some(self.subagent_id.trim().to_string());
        }
        if !self.agent_id.trim().is_empty() {
            return Some(self.agent_id.trim().to_string());
        }
        for k in ["TOKENCRUNCH_AGENT_ID", "CLAUDE_AGENT_ID"] {
            if let Ok(v) = std::env::var(k) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    }

    fn resolved_is_subagent(&self) -> bool {
        self.is_subagent
            || !self.subagent_id.trim().is_empty()
            || !self.parent_session_id.trim().is_empty()
            || matches!(
                self.agent_role.trim().to_ascii_lowercase().as_str(),
                "subagent" | "worker" | "builder" | "child"
            )
            || crate::config::detect_env_subagent()
    }
}

/// Entrypoint for `tokencrunch claude-hook` (Claude Code PreToolUse / PostToolUse JSON protocol).
/// Always fails open on parse error, crash, or timeout budget exhaustion.
pub fn run_claude_hook() {
    let res = std::panic::catch_unwind(run_claude_hook_inner);
    if res.is_err() {
        println!("{{}}");
    }
}

fn run_claude_hook_inner() {
    let t0 = Instant::now();
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() || input.trim().is_empty() {
        println!("{{}}");
        return;
    }
    let Ok(payload) = serde_json::from_str::<ClaudeHookInput>(&input) else {
        println!("{{}}");
        return;
    };
    let cwd_path = (!payload.cwd.is_empty()).then(|| resolve_fs_path(&payload.cwd));
    let agent_id = payload.resolved_agent_id();
    let is_subagent = payload.resolved_is_subagent();
    let config = Config::load_for_hook(cwd_path.as_deref(), agent_id.as_deref(), is_subagent);
    if !config.is_active_for_session(Some(&payload.session_id)) {
        println!("{{}}");
        return;
    }

    let out = match payload.hook_event_name.as_str() {
        "PreToolUse" => handle_claude_pre_tool_use(&payload, &config),
        "PostToolUse" => handle_claude_post_tool_use(&payload, &config),
        _ => json!({}),
    };
    if std::env::var("TOKENCRUNCH_DEBUG_TIMING").as_deref() == Ok("1") {
        eprintln!(
            "[tokencrunch] claude-hook {}:{} completed in {:.2}ms",
            payload.hook_event_name,
            payload.tool_name,
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
}

pub fn handle_claude_pre_tool_use(payload: &ClaudeHookInput, config: &Config) -> Value {
    let started = Instant::now();
    let budget = Duration::from_millis(config.hook_timeout_ms);
    let agent_id = payload.resolved_agent_id();
    let sf = state_path_for_agent(&payload.session_id, agent_id.as_deref());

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

            let inner_cmd = unwrap_wsl_command(cmd);
            let norm = normalize_command_for_loop(cmd);
            // Background commands (dev servers, watchers) must stream: `exec` buffers until exit.
            let is_background = payload
                .tool_input
                .get("run_in_background")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            // Fast zero-state-I/O path when guards are off (e.g. `distill-only` preset)
            if !config.enable_loop_guard && !config.enable_repeat_read_guard {
                if !config.enable_cmd_distill
                    || is_background
                    || should_skip_cmd_wrap(cmd)
                    || should_skip_cmd_wrap(&inner_cmd)
                    || config.extra_skip_commands.iter().any(|p| {
                        !p.is_empty() && (cmd.contains(p.as_str()) || inner_cmd.contains(p.as_str()))
                    })
                    || started.elapsed() >= budget
                {
                    return json!({});
                }
                let Ok(exe) = std::env::current_exe() else {
                    return json!({});
                };
                let spill_tag = agent_id.as_deref().unwrap_or("lead");
                let spill = plugin_data_dir().join("cmd-logs").join(format!(
                    "{}-{}-{}-{}.log",
                    sanitize_id(&payload.session_id),
                    sanitize_id(spill_tag),
                    now_unix(),
                    ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                let wrapped = build_wrapped_exec_cmd(
                    &exe,
                    &spill,
                    config.cmd_distill_min_bytes,
                    (!payload.session_id.is_empty()).then_some(payload.session_id.as_str()),
                    agent_id.as_deref(),
                    cmd,
                );
                let mut updated = payload.tool_input.clone();
                if let Some(obj) = updated.as_object_mut() {
                    obj.insert(cmd_key.to_string(), Value::String(wrapped));
                }
                return json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "allow",
                        "updatedInput": updated
                    }
                });
            }

            if !payload.session_id.is_empty() {
                let mut st = load_state(&sf);
                st.step_counter = st.step_counter.saturating_add(1);

                // False-cut detection: did the agent inspect the raw spill log or immediately re-run a distilled command?
                check_false_cut_on_cmd(&payload.session_id, agent_id.as_deref(), &st, cmd, &norm);

                // Polling-safe loop guard check
                if config.enable_loop_guard
                    && !norm.is_empty()
                    && !is_polling_or_readonly_command(&inner_cmd)
                    && !is_exit1_not_found_command(&inner_cmd)
                    && !is_loop_guard_allowlisted(cmd, &inner_cmd, &config.loop_guard_allow_patterns)
                    && st.last_failed_cmd == norm
                    && st.consecutive_failures >= config.loop_guard_max_failures
                {
                    let count = st.consecutive_failures;
                    st.consecutive_failures = 0;
                    save_state(&sf, &st);
                    record(
                        &payload.session_id,
                        &MetricEvent::GuardFired {
                            ts: now_unix(),
                            guard: "loop_guard".to_string(),
                            detail: norm.chars().take(120).collect(),
                            agent_id: agent_id.clone(),
                        },
                    );
                    return json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "deny",
                            "permissionDecisionReason": format_loop_guard_reason(&norm, count)
                        }
                    });
                }

                if !config.enable_cmd_distill
                    || is_background
                    || should_skip_cmd_wrap(cmd)
                    || should_skip_cmd_wrap(&inner_cmd)
                    || config.extra_skip_commands.iter().any(|p| {
                        !p.is_empty() && (cmd.contains(p.as_str()) || inner_cmd.contains(p.as_str()))
                    })
                    || started.elapsed() >= budget
                {
                    save_state(&sf, &st);
                    return json!({});
                }

                let Ok(exe) = std::env::current_exe() else {
                    save_state(&sf, &st);
                    return json!({});
                };
                let spill_tag = agent_id.as_deref().unwrap_or("lead");
                let spill = plugin_data_dir().join("cmd-logs").join(format!(
                    "{}-{}-{}-{}.log",
                    sanitize_id(&payload.session_id),
                    sanitize_id(spill_tag),
                    now_unix(),
                    ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));

                st.last_distilled_cmd = norm;
                st.last_distilled_spill = spill.display().to_string();
                st.last_distilled_step = st.step_counter;
                save_state(&sf, &st);

                let wrapped = build_wrapped_exec_cmd(
                    &exe,
                    &spill,
                    config.cmd_distill_min_bytes,
                    Some(&payload.session_id),
                    agent_id.as_deref(),
                    cmd,
                );
                let mut updated = payload.tool_input.clone();
                if let Some(obj) = updated.as_object_mut() {
                    obj.insert(cmd_key.to_string(), Value::String(wrapped));
                }
                return json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "allow",
                        "updatedInput": updated
                    }
                });
            }

            // Sessionless fallback wrapping
            if !config.enable_cmd_distill
                || is_background
                || should_skip_cmd_wrap(cmd)
                || should_skip_cmd_wrap(&inner_cmd)
                || started.elapsed() >= budget
            {
                return json!({});
            }
            let Ok(exe) = std::env::current_exe() else {
                return json!({});
            };
            let spill = plugin_data_dir().join("cmd-logs").join(format!(
                "anon-{}-{}.log",
                now_unix(),
                ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let wrapped = build_wrapped_exec_cmd(
                &exe,
                &spill,
                config.cmd_distill_min_bytes,
                None,
                agent_id.as_deref(),
                cmd,
            );
            let mut updated = payload.tool_input.clone();
            if let Some(obj) = updated.as_object_mut() {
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
        "Read" => {
            // Fast zero-I/O exit when both read narrowing and repeat-read guard are disabled
            if !config.enable_read_narrow && !config.enable_repeat_read_guard {
                return json!({});
            }
            let Some(path_str) = payload
                .tool_input
                .get("file_path")
                .or_else(|| payload.tool_input.get("path"))
                .and_then(|v| v.as_str())
            else {
                return json!({});
            };
            let resolved_path = resolve_fs_path(path_str);
            let norm_key = normalize_path_key(path_str);

            let req_start = payload
                .tool_input
                .get("offset")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(0);
            let req_end = match payload.tool_input.get("limit").and_then(|v| v.as_u64()) {
                Some(lim) => req_start.saturating_add(lim as usize),
                None => usize::MAX,
            };

            let mut was_recently_edited = false;
            if !payload.session_id.is_empty() {
                let mut st = load_state(&sf);
                st.step_counter = st.step_counter.saturating_add(1);

                // False-cut signal: agent opened the spill log right after distillation
                if !st.last_distilled_spill.is_empty()
                    && st.step_counter.saturating_sub(st.last_distilled_step) <= 4
                    && normalize_path_key(&st.last_distilled_spill) == norm_key
                {
                    record(
                        &payload.session_id,
                        &MetricEvent::FalseCutSuspected {
                            ts: now_unix(),
                            cmd: st.last_distilled_cmd.clone(),
                            reason: "agent opened raw spill log immediately after distillation"
                                .to_string(),
                            agent_id: agent_id.clone(),
                        },
                    );
                }

                was_recently_edited = st.recently_edited_paths.iter().any(|p| p == &norm_key);

                // Hash + mtime verified Repeat-Read Guard
                if config.enable_repeat_read_guard && started.elapsed() < budget {
                    if let Some(decision) = check_repeat_read(
                        &resolved_path,
                        path_str,
                        &norm_key,
                        req_start,
                        req_end,
                        st.step_counter,
                        config.repeat_read_window_steps,
                        &payload.session_id,
                        agent_id.as_deref(),
                        &mut st,
                    ) {
                        save_state(&sf, &st);
                        return json!({
                            "hookSpecificOutput": {
                                "hookEventName": "PreToolUse",
                                "permissionDecision": "deny",
                                "permissionDecisionReason": decision
                            }
                        });
                    }
                }
                save_state(&sf, &st);
            }

            // Read narrowing is OFF by default (`enableReadNarrow: false`), skips files edited
            // in this session, skips ranged reads, and skips <2000-line files.
            if !config.enable_read_narrow
                || was_recently_edited
                || payload.tool_input.get("offset").is_some()
                || payload.tool_input.get("limit").is_some()
                || payload.transcript_path.is_empty()
                || started.elapsed() >= budget
            {
                return json!({});
            }
            let task = read_claude_recent_prompt(&resolve_fs_path(&payload.transcript_path));
            if task.is_empty() {
                return json!({});
            }
            // Only call remote Jev on PreToolUse if user explicitly configured hookTimeoutMs > 500
            let client = if config.hook_timeout_ms > 500 {
                config.api_key.as_ref().map(|api_key| {
                    JevClient::new(
                        api_key.clone(),
                        Some(config.model.clone()),
                        Some(config.base_url.clone()),
                    )
                    .with_timeout(Duration::from_millis(config.hook_timeout_ms.min(3500)))
                })
            } else {
                None
            };
            let asker: Option<&dyn crate::jev::JevAsker> =
                client.as_ref().map(|c| c as &dyn crate::jev::JevAsker);
            if let Ok(Some(sug)) = suggest_read_range(
                &resolved_path,
                &task,
                asker,
                config.read_narrow_min_lines,
                config.read_narrow_max_keep_ratio,
                config.keep_threshold,
            ) {
                let kept_lines = sug.end_line.saturating_sub(sug.start_line) + 1;
                let saved_lines = sug.total_lines.saturating_sub(kept_lines);
                record(
                    &payload.session_id,
                    &MetricEvent::ReadNarrow {
                        ts: now_unix(),
                        total_lines: sug.total_lines,
                        kept_lines,
                        est_tokens_saved: saved_lines * 10,
                        agent_id: agent_id.clone(),
                    },
                );
                let mut updated = payload.tool_input.clone();
                if let Some(obj) = updated.as_object_mut() {
                    obj.insert("offset".to_string(), json!(sug.start_line));
                    obj.insert("limit".to_string(), json!(kept_lines));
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

pub fn handle_claude_post_tool_use(payload: &ClaudeHookInput, config: &Config) -> Value {
    if payload.session_id.is_empty()
        || (!config.enable_loop_guard
            && !config.enable_repeat_read_guard
            && !config.enable_read_narrow)
    {
        return json!({});
    }
    let agent_id = payload.resolved_agent_id();
    let sf = state_path_for_agent(&payload.session_id, agent_id.as_deref());
    let mut st = load_state(&sf);

    match payload.tool_name.as_str() {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "apply_patch" => {
            let mut dirty = false;
            if st.consecutive_failures > 0 || !st.last_failed_cmd.is_empty() {
                st.last_failed_cmd.clear();
                st.last_failed_output_hash = 0;
                st.consecutive_failures = 0;
                dirty = true;
            }
            if !st.last_distilled_cmd.is_empty() {
                st.last_distilled_cmd.clear();
                dirty = true;
            }
            if let Some(p) = payload
                .tool_input
                .get("file_path")
                .or_else(|| payload.tool_input.get("path"))
                .or_else(|| payload.tool_input.get("Path"))
                .and_then(|v| v.as_str())
            {
                let norm = normalize_path_key(p);
                let before = st.recent_reads.len();
                st.recent_reads.retain(|r| r.path != norm);
                if st.recent_reads.len() != before {
                    dirty = true;
                }
                if !st.recently_edited_paths.iter().any(|x| x == &norm) {
                    st.recently_edited_paths.push(norm);
                    if st.recently_edited_paths.len() > 64 {
                        st.recently_edited_paths.remove(0);
                    }
                    dirty = true;
                }
            }
            if dirty {
                save_state(&sf, &st);
            }
        }
        "Bash" | "shell" | "exec_command" if config.enable_loop_guard => {
            let cmd_opt = payload
                .tool_input
                .get("command")
                .or_else(|| payload.tool_input.get("cmd"))
                .and_then(|v| v.as_str());
            if let Some(cmd) = cmd_opt {
                let inner = unwrap_wsl_command(cmd);
                let norm = normalize_command_for_loop(cmd);
                // Never accumulate spin-loop failures for polling, read-only, exit-1-not-found, or allowlisted commands
                if is_polling_or_readonly_command(&inner)
                    || is_exit1_not_found_command(&inner)
                    || is_loop_guard_allowlisted(cmd, &inner, &config.loop_guard_allow_patterns)
                {
                    return json!({});
                }

                let exit_code = payload
                    .tool_response
                    .get("exitCode")
                    .or_else(|| payload.tool_response.get("exit_code"))
                    .or_else(|| payload.tool_response.get("returnCode"))
                    .and_then(|v| v.as_i64());
                let stdout_str = payload
                    .tool_response
                    .get("stdout")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let stderr_str = payload
                    .tool_response
                    .get("stderr")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let is_err = payload
                    .tool_response
                    .get("interrupted")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || exit_code.map(|c| c != 0).unwrap_or(false)
                    || stderr_str.contains("error:")
                    || stderr_str.contains("ERROR:")
                    || stderr_str.contains("FAILED");

                if is_err {
                    let combined = format!("{stdout_str}\n{stderr_str}");
                    let out_hash = fnv1a64_bytes(combined.as_bytes());
                    if st.last_failed_cmd == norm && st.last_failed_output_hash == out_hash {
                        st.consecutive_failures += 1;
                    } else {
                        // Either a new command OR output changed since last run -> reset streak to 1
                        st.last_failed_cmd = norm;
                        st.last_failed_output_hash = out_hash;
                        st.consecutive_failures = 1;
                    }
                    save_state(&sf, &st);
                } else if st.consecutive_failures > 0 {
                    st.last_failed_cmd.clear();
                    st.last_failed_output_hash = 0;
                    st.consecutive_failures = 0;
                    save_state(&sf, &st);
                }
            }
        }
        _ => {}
    }
    json!({})
}

fn check_false_cut_on_cmd(
    session_id: &str,
    agent_id: Option<&str>,
    st: &ConversationHookState,
    raw_cmd: &str,
    norm_cmd: &str,
) {
    if st.last_distilled_step == 0 || st.step_counter.saturating_sub(st.last_distilled_step) > 4 {
        return;
    }
    if !st.last_distilled_spill.is_empty() {
        let spill_fwd = st.last_distilled_spill.replace('\\', "/");
        let cmd_fwd = raw_cmd.replace('\\', "/");
        if cmd_fwd.contains(&spill_fwd) && !cmd_fwd.contains("tokencrunch find") {
            record(
                session_id,
                &MetricEvent::FalseCutSuspected {
                    ts: now_unix(),
                    cmd: st.last_distilled_cmd.clone(),
                    reason: "agent inspected raw spill log via shell command".to_string(),
                    agent_id: agent_id.map(str::to_string),
                },
            );
            return;
        }
    }
    if !st.last_distilled_cmd.is_empty()
        && st.last_distilled_cmd == norm_cmd
        && !is_polling_or_readonly_command(&unwrap_wsl_command(raw_cmd))
    {
        record(
            session_id,
            &MetricEvent::FalseCutSuspected {
                ts: now_unix(),
                cmd: norm_cmd.chars().take(120).collect(),
                reason: "agent re-ran distilled command without edits".to_string(),
                agent_id: agent_id.map(str::to_string),
            },
        );
    }
}

fn build_wrapped_exec_cmd(
    exe: &Path,
    spill: &Path,
    min_bytes: usize,
    conv_id: Option<&str>,
    agent_id: Option<&str>,
    orig_cmd: &str,
) -> String {
    let exe_str = format_path_for_posix_shell(exe);
    let spill_str = format_path_for_posix_shell(spill);
    let needs_msys_nopathconv = cfg!(windows)
        && (orig_cmd.contains("MSYS_NO_PATHCONV=1")
            || orig_cmd.trim_start().starts_with("wsl ")
            || orig_cmd.trim_start().starts_with("wsl.exe "));
    let prefix = if needs_msys_nopathconv {
        "MSYS_NO_PATHCONV=1 "
    } else {
        ""
    };

    let mut out = format!(
        "{prefix}{} exec --spill {} --min-bytes {}",
        shell_quote(&exe_str),
        shell_quote(&spill_str),
        min_bytes
    );
    if let Some(cid) = conv_id.filter(|s| !s.is_empty()) {
        out.push_str(&format!(" --conv {}", shell_quote(cid)));
    }
    if let Some(aid) = agent_id.filter(|s| !s.is_empty()) {
        out.push_str(&format!(" --agent {}", shell_quote(aid)));
    }
    out.push_str(&format!(" -- {}", shell_quote(orig_cmd)));
    out
}

fn format_loop_guard_reason(norm: &str, count: usize) -> String {
    let preview: String = norm.chars().take(120).collect();
    format!(
        "tokencrunch loop guard: `{preview}` failed {count}x in a row with identical output and no file edits in between. \
         Inspect the error or edit code first. \
         To bypass: retry once (auto-resets), set `TOKENCRUNCH_LOOP_GUARD=0` (or `TOKENCRUNCH_DISABLED=1`), \
         or add a regex to `loopGuardAllowPatterns` in `.tokencrunch.json`."
    )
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

/// Strips leading env assignments (`MSYS_NO_PATHCONV=1`, `FOO=bar`, `env ...`) and unwraps
/// `wsl [-d distro] [-u user] [--cd dir] [--exec|-e|--] [bash|sh] [-lc|-c] '<inner>'`
/// so loop-guard, polling detection, and distillation see the true inner command.
pub fn unwrap_wsl_command(cmd: &str) -> String {
    let mut s = strip_leading_env_assignments(cmd.trim());
    let first = s.split_whitespace().next().unwrap_or("");
    let first_base = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    if first_base != "wsl" && first_base != "wsl.exe" {
        return s.to_string();
    }

    // Consume `wsl` token
    s = s[first.len()..].trim_start();

    // Consume wsl flags
    loop {
        let tok = s.split_whitespace().next().unwrap_or("");
        if tok.is_empty() {
            return String::new();
        }
        match tok {
            "-d" | "--distribution" | "-u" | "--user" | "--cd" | "--shell-type" => {
                s = s[tok.len()..].trim_start();
                if let Some(val) = consume_one_shell_token(s) {
                    s = val.1.trim_start();
                }
            }
            "-e" | "--exec" | "--" | "--system" | "--debug-shell" => {
                s = s[tok.len()..].trim_start();
                if tok == "--" {
                    break;
                }
            }
            t if t.starts_with("--distribution=")
                || t.starts_with("--user=")
                || t.starts_with("--cd=") =>
            {
                s = s[t.len()..].trim_start();
            }
            _ => break,
        }
    }

    // Now check for `[bash|sh|zsh] [-lc|-c|-ec|-ic] '<inner>'`
    let Some((sh_tok, after_sh)) = consume_one_shell_token(s) else {
        return s.to_string();
    };
    let sh_base = Path::new(&sh_tok)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&sh_tok)
        .to_ascii_lowercase();
    if matches!(sh_base.as_str(), "bash" | "sh" | "zsh" | "dash") {
        let mut rest = after_sh.trim_start();
        let mut found_c = false;
        while let Some((flag, after_flag)) = consume_one_shell_token(rest) {
            if flag == "-c"
                || flag == "-lc"
                || flag == "-cl"
                || flag == "-ec"
                || flag == "-ce"
                || flag == "-ic"
                || flag == "-euo"
            {
                rest = after_flag.trim_start();
                if flag == "-euo" {
                    // consume pipefail arg
                    if let Some((_, after_opt)) = consume_one_shell_token(rest) {
                        rest = after_opt.trim_start();
                    }
                    continue;
                }
                found_c = true;
                break;
            } else if flag.starts_with('-') && flag.len() <= 4 {
                rest = after_flag.trim_start();
                if flag.contains('c') {
                    found_c = true;
                    break;
                }
            } else {
                break;
            }
        }
        if found_c {
            if let Some((inner, _)) = consume_one_shell_token(rest) {
                return strip_leading_env_assignments(inner.trim()).to_string();
            }
        }
    }

    strip_leading_env_assignments(s.trim()).to_string()
}

fn strip_leading_env_assignments(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(after_env) = trimmed.strip_prefix("env ") {
            s = after_env.trim_start();
            continue;
        }
        let tok = trimmed.split_whitespace().next().unwrap_or("");
        if let Some((k, _)) = tok.split_once('=') {
            if !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !k.as_bytes()[0].is_ascii_digit()
            {
                s = &trimmed[tok.len()..];
                continue;
            }
        }
        return trimmed;
    }
}

/// Parses one shell token (handling single quotes with `'\''`, double quotes with `\"`, or bare words).
fn consume_one_shell_token(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
                i += 1;
            } else {
                let ch = s[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        } else if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                let next = bytes[i + 1];
                if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                    out.push(next as char);
                    i += 2;
                    continue;
                }
            }
            if b == b'"' {
                in_double = false;
                i += 1;
            } else {
                let ch = s[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        } else if b == b'\'' {
            in_single = true;
            i += 1;
        } else if b == b'"' {
            in_double = true;
            i += 1;
        } else if b.is_ascii_whitespace() {
            break;
        } else {
            let ch = s[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Some((out, &s[i..]))
}

/// Returns true if every stage of `cmd` (after unwrapping `wsl ... bash -c`) is a read-only
/// inspection or polling command (e.g. `test -e`, `grep RESULT PROVE_RESULT.txt`, `tail -3 STATUS.txt`,
/// `ls dir | grep READY`, `while ... sleep ...`).
pub fn is_polling_or_readonly_command(cmd: &str) -> bool {
    let unwrapped = unwrap_wsl_command(cmd);
    let trimmed = unwrapped.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Explicit sleep/wait polling loops
    if lower.contains("sleep ")
        && (lower.starts_with("while ")
            || lower.starts_with("until ")
            || lower.starts_with("sleep ")
            || lower.starts_with("for "))
    {
        return true;
    }
    // Never treat output redirections (writing files) as read-only unless redirecting to /dev/null
    if (trimmed.contains(" > ") || trimmed.contains(" >> "))
        && !trimmed.contains("/dev/null")
        && !trimmed.contains("2>&1")
    {
        return false;
    }

    let segments = split_shell_segments(trimmed);
    if segments.is_empty() {
        return false;
    }
    segments.iter().all(|seg| is_readonly_segment(seg))
}

fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = cmd.as_bytes();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'|' | b';' if !in_single && !in_double => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                if i + 1 < bytes.len() && bytes[i] == b'|' && bytes[i + 1] == b'|' {
                    i += 1;
                }
                start = i + 1;
            }
            b'&' if !in_single && !in_double && i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                i += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn segment_command_name(seg: &str) -> (&str, Vec<&str>) {
    let cleaned = strip_leading_env_assignments(seg.trim())
        .trim_start_matches('!')
        .trim_start();
    let parts: Vec<&str> = cleaned.split_whitespace().collect();
    let first = parts.first().copied().unwrap_or("");
    let base = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first);
    (base, parts)
}

fn is_readonly_segment(seg: &str) -> bool {
    let (base, parts) = segment_command_name(seg);
    let low = base.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "test"
            | "["
            | "[["
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "ls"
            | "dir"
            | "stat"
            | "cat"
            | "head"
            | "tail"
            | "wc"
            | "find"
            | "fd"
            | "ps"
            | "pgrep"
            | "pidof"
            | "sleep"
            | "true"
            | "false"
            | "echo"
            | "printf"
            | "date"
            | "pwd"
            | "which"
            | "where"
            | "awk"
            | "cut"
            | "sort"
            | "uniq"
            | "tr"
            | "jq"
            | "readlink"
            | "realpath"
            | "basename"
            | "dirname"
            | "file"
            | "md5sum"
            | "sha256sum"
            | "cksum"
            | "diff"
            | "cmp"
            | "env"
            | "printenv"
            | "whoami"
            | "hostname"
            | "uname"
            | "df"
            | "du"
            | "free"
            | "uptime"
            | "cd"
            | "test-path"
            | "get-content"
            | "select-string"
            | "get-childitem"
            | "start-sleep"
    ) {
        return true;
    }
    // `sed -n` is read-only; `sed -i` mutates files
    if low == "sed" {
        return !parts.iter().any(|p| *p == "-i" || p.starts_with("-i"));
    }
    if low == "git" {
        if let Some(&sub) = parts.get(1) {
            return matches!(
                sub,
                "status"
                    | "log"
                    | "diff"
                    | "show"
                    | "rev-parse"
                    | "branch"
                    | "tag"
                    | "ls-files"
                    | "describe"
            );
        }
    }
    false
}

/// Commands where exit code 1 means "not found / condition false yet" rather than a broken build.
pub fn is_exit1_not_found_command(cmd: &str) -> bool {
    let unwrapped = unwrap_wsl_command(cmd);
    let segments = split_shell_segments(unwrapped.trim());
    let Some(last) = segments.last() else {
        return false;
    };
    let (base, _) = segment_command_name(last);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "test"
            | "["
            | "[["
            | "find"
            | "ls"
            | "pgrep"
            | "pidof"
            | "diff"
            | "cmp"
            | "test-path"
            | "select-string"
    )
}

fn is_loop_guard_allowlisted(raw_cmd: &str, inner_cmd: &str, patterns: &[String]) -> bool {
    for pat in patterns {
        let p = pat.trim();
        if p.is_empty() {
            continue;
        }
        if let Ok(re) = regex_lite::Regex::new(p) {
            if re.is_match(raw_cmd) || re.is_match(inner_cmd) {
                return true;
            }
        } else if raw_cmd.contains(p) || inner_cmd.contains(p) {
            return true;
        }
    }
    false
}

fn normalize_command_for_loop(cmd: &str) -> String {
    let trimmed = cmd.trim();
    // Unwrap our own `... exec ... -- '<orig>'` wrapper when PostToolUse reports rewritten args
    let inner = if trimmed.contains("tokencrunch") || trimmed.contains("agy-jev-compact") {
        if let Some((_, after)) = trimmed.rsplit_once(" -- ") {
            if let Some((unq, _)) = consume_one_shell_token(after.trim()) {
                unq
            } else {
                after.trim().to_string()
            }
        } else {
            trimmed.to_string()
        }
    } else {
        trimmed.to_string()
    };
    inner.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn handle_post_tool_use(payload: &HookInput, config: &Config) -> Value {
    if payload.conversation_id.is_empty() {
        return json!({});
    }
    let Some(ref tc) = payload.tool_call else {
        return json!({});
    };
    let agent_id = (!payload.agent_id.is_empty()).then_some(payload.agent_id.as_str());
    let state_file = state_path_for_agent(&payload.conversation_id, agent_id);
    let mut state = load_state(&state_file);

    match tc.name.as_str() {
        "edit_file" | "write_file" => {
            let mut dirty = false;
            if state.consecutive_failures > 0 || !state.last_failed_cmd.is_empty() {
                state.last_failed_cmd.clear();
                state.last_failed_output_hash = 0;
                state.consecutive_failures = 0;
                dirty = true;
            }
            if !state.last_distilled_cmd.is_empty() {
                state.last_distilled_cmd.clear();
                dirty = true;
            }
            if let Some(p) = tc
                .args
                .get("Path")
                .or_else(|| tc.args.get("path"))
                .or_else(|| tc.args.get("file_path"))
                .and_then(|v| v.as_str())
            {
                let norm = normalize_path_key(p);
                let before = state.recent_reads.len();
                state.recent_reads.retain(|r| r.path != norm);
                if state.recent_reads.len() != before {
                    dirty = true;
                }
                if !state.recently_edited_paths.iter().any(|x| x == &norm) {
                    state.recently_edited_paths.push(norm);
                    if state.recently_edited_paths.len() > 64 {
                        state.recently_edited_paths.remove(0);
                    }
                    dirty = true;
                }
            }
            if dirty {
                save_state(&state_file, &state);
            }
        }
        "run_command" if config.enable_loop_guard => {
            if let Some(cmd) = tc.args.get("CommandLine").and_then(|v| v.as_str()) {
                let inner = unwrap_wsl_command(cmd);
                let norm = normalize_command_for_loop(cmd);
                if is_polling_or_readonly_command(&inner)
                    || is_exit1_not_found_command(&inner)
                    || is_loop_guard_allowlisted(cmd, &inner, &config.loop_guard_allow_patterns)
                {
                    return json!({});
                }
                if payload.error.trim().is_empty() {
                    if state.consecutive_failures > 0 {
                        state.last_failed_cmd.clear();
                        state.last_failed_output_hash = 0;
                        state.consecutive_failures = 0;
                        save_state(&state_file, &state);
                    }
                } else {
                    let err_hash = fnv1a64_bytes(payload.error.as_bytes());
                    if state.last_failed_cmd == norm && state.last_failed_output_hash == err_hash {
                        state.consecutive_failures += 1;
                    } else {
                        state.last_failed_cmd = norm;
                        state.last_failed_output_hash = err_hash;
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
    let started = Instant::now();
    let budget = Duration::from_millis(config.hook_timeout_ms);

    let Some(cmd) = tc.args.get("CommandLine").and_then(|v| v.as_str()) else {
        return allow();
    };
    let inner_cmd = unwrap_wsl_command(cmd);
    let norm = normalize_command_for_loop(cmd);
    let agent_id = (!payload.agent_id.is_empty()).then_some(payload.agent_id.as_str());

    // Polling-safe retry-loop breaker
    if !payload.conversation_id.is_empty() {
        let state_file = state_path_for_agent(&payload.conversation_id, agent_id);
        let mut state = load_state(&state_file);
        state.step_counter = payload.step_idx.max(state.step_counter.saturating_add(1));

        check_false_cut_on_cmd(&payload.conversation_id, agent_id, &state, cmd, &norm);

        if config.enable_loop_guard
            && !norm.is_empty()
            && !is_polling_or_readonly_command(&inner_cmd)
            && !is_exit1_not_found_command(&inner_cmd)
            && !is_loop_guard_allowlisted(cmd, &inner_cmd, &config.loop_guard_allow_patterns)
            && state.last_failed_cmd == norm
            && state.consecutive_failures >= config.loop_guard_max_failures
        {
            let count = state.consecutive_failures;
            state.consecutive_failures = 0;
            save_state(&state_file, &state);
            record(
                &payload.conversation_id,
                &MetricEvent::GuardFired {
                    ts: now_unix(),
                    guard: "loop_guard".to_string(),
                    detail: norm.chars().take(120).collect(),
                    agent_id: agent_id.map(str::to_string),
                },
            );
            return json!({
                "decision": "deny",
                "reason": format_loop_guard_reason(&norm, count)
            });
        }
    }

    if !config.enable_cmd_distill || started.elapsed() >= budget {
        return allow();
    }

    if !config.distill_bypass_sandbox
        && tc
            .args
            .get("BypassSandbox")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return allow();
    }
    if tc
        .args
        .get("IsDaemon")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return allow();
    }

    if should_skip_cmd_wrap(cmd)
        || should_skip_cmd_wrap(&inner_cmd)
        || config.extra_skip_commands.iter().any(|p| {
            !p.is_empty() && (cmd.contains(p.as_str()) || inner_cmd.contains(p.as_str()))
        })
    {
        return allow();
    }

    let Ok(exe) = std::env::current_exe() else {
        return allow();
    };
    let bin_name = if cfg!(windows) {
        "tokencrunch.exe"
    } else {
        "tokencrunch"
    };
    let (sandbox_exe, spill_dir) = if !payload.artifact_directory_path.is_empty() {
        let art = resolve_fs_path(&payload.artifact_directory_path);
        let staged = art.join("scratch/bin").join(bin_name);
        let bin = stage_binary_for_sandbox(&exe, &staged).unwrap_or(exe);
        (bin, art.join("scratch/cmd-logs"))
    } else {
        let base = std::env::temp_dir().join("tokencrunch-bin");
        let staged = base.join(bin_name);
        let bin = stage_binary_for_sandbox(&exe, &staged).unwrap_or(exe);
        (bin, std::env::temp_dir().join("tokencrunch").join("cmd-logs"))
    };
    let spill_file = spill_dir.join(format!("step-{}.log", payload.step_idx));

    if !payload.conversation_id.is_empty() {
        let state_file = state_path_for_agent(&payload.conversation_id, agent_id);
        let mut state = load_state(&state_file);
        state.last_distilled_cmd = norm;
        state.last_distilled_spill = spill_file.display().to_string();
        state.last_distilled_step = payload.step_idx.max(state.step_counter);
        save_state(&state_file, &state);
    }

    let wrapped = build_wrapped_exec_cmd(
        &sandbox_exe,
        &spill_file,
        config.cmd_distill_min_bytes,
        (!payload.conversation_id.is_empty()).then_some(payload.conversation_id.as_str()),
        agent_id,
        cmd,
    );

    json!({
        "decision": "allow",
        "overwrite": {
            "CommandLine": wrapped
        }
    })
}

/// Stages our binary inside a sandbox-executable path once per session.
/// On Windows, never attempts to overwrite a running `.exe` in-place (returns `src` if locked).
fn stage_binary_for_sandbox(src: &Path, dst: &Path) -> Option<PathBuf> {
    let src_meta = fs::metadata(src).ok()?;
    if let Ok(dst_meta) = fs::metadata(dst) {
        if dst_meta.len() == src_meta.len() && dst_meta.modified().ok() == src_meta.modified().ok() {
            return Some(dst.to_path_buf());
        }
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let tmp = dst.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::hard_link(src, &tmp).is_err() {
        fs::copy(src, &tmp).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
    }
    if fs::rename(&tmp, dst).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(dst.to_path_buf())
}

pub fn should_skip_cmd_wrap(cmd: &str) -> bool {
    let t = cmd.trim();
    if t.is_empty() || t.len() < 4 {
        return true;
    }
    if t.contains("tokencrunch") || t.contains("agy-jev-compact") {
        return true;
    }
    // Never wrap trivial polling/status checks so polling stays sub-millisecond & untouched
    if is_polling_or_readonly_command(t) {
        let unwrapped = unwrap_wsl_command(t);
        let (base, parts) = segment_command_name(&unwrapped);
        // Still allow wrapping big `git diff` / `git log` or `rg`/`grep` across whole repo
        let is_big_git = base == "git" && matches!(parts.get(1).copied(), Some("diff" | "log"));
        let is_big_search = matches!(base, "rg" | "grep") && !unwrapped.contains('|');
        if !is_big_git && !is_big_search {
            return true;
        }
    }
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
            | "where"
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
    if first_word == "git" {
        if let Some(&sub) = parts.get(1) {
            if matches!(
                sub,
                "status" | "branch" | "rev-parse" | "add" | "commit" | "checkout" | "switch" | "init"
            ) {
                return true;
            }
        }
    }
    false
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn hash_file_fast(path: &Path, file_len: u64) -> Option<u64> {
    if file_len <= 8 * 1024 * 1024 {
        let data = fs::read(path).ok()?;
        return Some(fnv1a64_bytes(&data));
    }
    // For huge files (>8MB), hash first 64KB + last 64KB + file_len
    use std::io::{Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 65_536];
    let n1 = f.read(&mut buf).ok()?;
    let mut h = fnv1a64_bytes(&buf[..n1]);
    let _ = f.seek(SeekFrom::End(-65_536));
    let n2 = f.read(&mut buf).ok()?;
    h ^= fnv1a64_bytes(&buf[..n2]).rotate_left(17);
    h ^= file_len;
    Some(h)
}

#[allow(clippy::too_many_arguments)]
fn check_repeat_read(
    resolved_path: &Path,
    display_path: &str,
    norm_key: &str,
    req_start: usize,
    req_end: usize,
    step_idx: usize,
    window_steps: usize,
    session_id: &str,
    agent_id: Option<&str>,
    state: &mut ConversationHookState,
) -> Option<String> {
    let meta = fs::metadata(resolved_path).ok()?;
    if !meta.is_file() || meta.len() < 3_072 {
        return None;
    }
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_len = meta.len();
    let content_hash = hash_file_fast(resolved_path, file_len)?;

    let mut matched_idx: Option<usize> = None;
    for (idx, r) in state.recent_reads.iter().enumerate() {
        if r.path == norm_key
            && r.mtime_secs == mtime_secs
            && r.file_len == file_len
            && r.content_hash == content_hash
            && step_idx.saturating_sub(r.step_idx) <= window_steps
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
            let est_tok = ((file_len as usize) / 4).min(12_000);
            record(
                session_id,
                &MetricEvent::RepeatReadBlocked {
                    ts: now_unix(),
                    est_tokens_saved: est_tok,
                    agent_id: agent_id.map(str::to_string),
                },
            );
            let range_str = if req_start == 0 && req_end == usize::MAX {
                "full file".to_string()
            } else {
                format!("L{req_start}-L{req_end}")
            };
            return Some(format!(
                "tokencrunch repeat-read guard: `{display_path}` ({range_str}) was already read at step {prev_step} and is unchanged on disk (mtime, size, and content hash identical). Reuse those lines from context, or call read once more if you genuinely need a fresh copy (or set `TOKENCRUNCH_REPEAT_READ_GUARD=0`)."
            ));
        } else {
            state.recent_reads[mi].warned_once = false;
            state.recent_reads[mi].step_idx = step_idx;
            return None;
        }
    }

    // File is new or changed (different mtime, size, or content hash) -> replace any stale entry for same range
    state.recent_reads.retain(|r| !(r.path == norm_key && r.content_hash != content_hash));
    state.recent_reads.push(ReadRecord {
        path: norm_key.to_string(),
        start_line: req_start,
        end_line: req_end,
        mtime_secs,
        file_len,
        content_hash,
        step_idx,
        warned_once: false,
    });
    if state.recent_reads.len() > 48 {
        let drop_n = state.recent_reads.len() - 48;
        state.recent_reads.drain(0..drop_n);
    }
    None
}

fn handle_pre_read_file(payload: &HookInput, tc: &HookToolCall, config: &Config) -> Value {
    let allow = || json!({ "decision": "allow" });
    let started = Instant::now();
    let budget = Duration::from_millis(config.hook_timeout_ms);

    let Some(path_str) = tc.args.get("Path").and_then(|v| v.as_str()) else {
        return allow();
    };
    let resolved_path = resolve_fs_path(path_str);
    let norm_key = normalize_path_key(path_str);
    let agent_id = (!payload.agent_id.is_empty()).then_some(payload.agent_id.as_str());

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

    let mut was_recently_edited = false;

    if !payload.conversation_id.is_empty() {
        let state_file = state_path_for_agent(&payload.conversation_id, agent_id);
        let mut state = load_state(&state_file);
        was_recently_edited = state.recently_edited_paths.iter().any(|p| p == &norm_key);

        // False-cut signal if opening spill log directly
        if !state.last_distilled_spill.is_empty()
            && payload.step_idx.saturating_sub(state.last_distilled_step) <= 4
            && normalize_path_key(&state.last_distilled_spill) == norm_key
        {
            record(
                &payload.conversation_id,
                &MetricEvent::FalseCutSuspected {
                    ts: now_unix(),
                    cmd: state.last_distilled_cmd.clone(),
                    reason: "agent opened raw spill log immediately after distillation".to_string(),
                    agent_id: agent_id.map(str::to_string),
                },
            );
        }

        if config.enable_repeat_read_guard && started.elapsed() < budget {
            let user_lower = payload.last_user_input.to_ascii_lowercase();
            let explicit_reread = user_lower.contains("re-read")
                || user_lower.contains("reread")
                || user_lower.contains("read again")
                || user_lower.contains("fresh read");
            if !explicit_reread {
                if let Some(reason) = check_repeat_read(
                    &resolved_path,
                    path_str,
                    &norm_key,
                    req_start,
                    req_end,
                    payload.step_idx,
                    config.repeat_read_window_steps,
                    &payload.conversation_id,
                    agent_id,
                    &mut state,
                ) {
                    save_state(&state_file, &state);
                    return json!({
                        "decision": "deny",
                        "reason": reason
                    });
                }
                save_state(&state_file, &state);
            }
        }
    }

    // Move 2 narrowing is OFF by default, skips edited files, and only acts on un-ranged full reads
    if !config.enable_read_narrow
        || was_recently_edited
        || tc.args.get("StartLine").is_some()
        || tc.args.get("EndLine").is_some()
        || tc.args.get("ByteOffset").is_some()
        || started.elapsed() >= budget
    {
        return allow();
    }
    let task = if payload.last_user_input.trim().len() < 60 && !payload.transcript_path.is_empty() {
        let recent = read_recent_user_prompts(&resolve_fs_path(&payload.transcript_path), 3);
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

    let client = if config.hook_timeout_ms > 500 {
        config.api_key.as_ref().map(|api_key| {
            JevClient::new(
                api_key.clone(),
                Some(config.model.clone()),
                Some(config.base_url.clone()),
            )
            .with_timeout(Duration::from_millis(config.hook_timeout_ms.min(3500)))
        })
    } else {
        None
    };
    let asker: Option<&dyn crate::jev::JevAsker> =
        client.as_ref().map(|c| c as &dyn crate::jev::JevAsker);

    match suggest_read_range(
        &resolved_path,
        &task,
        asker,
        config.read_narrow_min_lines,
        config.read_narrow_max_keep_ratio,
        config.keep_threshold,
    ) {
        Ok(Some(sug)) => {
            let kept_lines = sug.end_line.saturating_sub(sug.start_line) + 1;
            let saved_lines = sug.total_lines.saturating_sub(kept_lines);
            record(
                &payload.conversation_id,
                &MetricEvent::ReadNarrow {
                    ts: now_unix(),
                    total_lines: sug.total_lines,
                    kept_lines,
                    est_tokens_saved: saved_lines * 10,
                    agent_id: agent_id.map(str::to_string),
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

    let transcript_path = resolve_fs_path(&payload.transcript_path);
    let Some(usage) = read_latest_usage(&transcript_path) else {
        return json!({});
    };

    if usage.total_context_tokens < config.compact_at_tokens {
        return json!({});
    }

    let agent_id = (!payload.agent_id.is_empty()).then_some(payload.agent_id.as_str());
    let state_file = state_path_for_agent(&payload.conversation_id, agent_id);
    let mut state = load_state(&state_file);

    if usage.total_context_tokens < state.last_triggered_tokens {
        state.last_triggered_tokens = 0;
    }

    if state.last_triggered_tokens > 0
        && usage.total_context_tokens < state.last_triggered_tokens + config.renotify_step_tokens
    {
        return json!({});
    }

    let Ok(messages) = parse_agy_transcript(&transcript_path, Some(&payload.conversation_id)) else {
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
        state.last_triggered_tokens = usage.total_context_tokens;
        state.last_triggered_step = usage.step_index;
        save_state(&state_file, &state);
        return json!({});
    }

    let anchors_path = if !payload.artifact_directory_path.is_empty() {
        resolve_fs_path(&payload.artifact_directory_path).join("jev-anchors.md")
    } else {
        plugin_data_dir()
            .join("anchors")
            .join(format!("{}.md", sanitize_id(&payload.conversation_id)))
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

fn sanitize_id(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

fn state_path_for_agent(conversation_id: &str, agent_id: Option<&str>) -> PathBuf {
    let cid = sanitize_id(conversation_id);
    let fname = match agent_id.filter(|s| !s.trim().is_empty()) {
        Some(aid) => format!("{cid}__{}.json", sanitize_id(aid)),
        None => format!("{cid}.json"),
    };
    plugin_data_dir().join("state").join(fname)
}

fn load_state(path: &Path) -> ConversationHookState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Atomic temp-file + rename write so 10–12 parallel subagents never see torn JSON.
fn save_state(path: &Path, state: &ConversationHookState) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string(state) else {
        return;
    };
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    if fs::write(&tmp, &json).is_ok() {
        if fs::rename(&tmp, path).is_err() {
            // Windows fallback when destination is briefly locked by another reader
            let _ = fs::write(path, &json);
            let _ = fs::remove_file(&tmp);
        }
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

        let make_bypass = || HookInput {
            hook_event_name: "PreToolUse".into(),
            conversation_id: "c-bypass".into(),
            transcript_path: String::new(),
            artifact_directory_path: String::new(),
            last_user_input: String::new(),
            cwd: String::new(),
            step_idx: 9,
            error: String::new(),
            agent_id: String::new(),
            is_subagent: false,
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
    fn unwraps_wsl_bash_and_msys_env_wrappers() {
        assert_eq!(
            unwrap_wsl_command("wsl -d Ubuntu -u root bash -c 'cmake --build build -j1'"),
            "cmake --build build -j1"
        );
        assert_eq!(
            unwrap_wsl_command(
                "MSYS_NO_PATHCONV=1 wsl.exe -d Ubuntu --cd /mnt/c/proj -- bash -lc \"ctest --output-on-failure\""
            ),
            "ctest --output-on-failure"
        );
        assert_eq!(
            unwrap_wsl_command("wsl -d Ubuntu -u root bash /mnt/c/work/prove.sh"),
            "bash /mnt/c/work/prove.sh"
        );
        assert_eq!(
            unwrap_wsl_command("MSYS_NO_PATHCONV=1 wsl -d Ubuntu bash -c 'ls /tmp/out | grep READY'"),
            "ls /tmp/out | grep READY"
        );
    }

    #[test]
    fn polling_and_readonly_commands_are_exempt_from_loop_guard() {
        assert!(is_polling_or_readonly_command("test -e /tmp/READY"));
        assert!(is_polling_or_readonly_command("grep RESULT PROVE_RESULT.txt"));
        assert!(is_polling_or_readonly_command("tail -3 STATUS.txt"));
        assert!(is_polling_or_readonly_command("ls dir | grep READY"));
        assert!(is_polling_or_readonly_command(
            "wsl -d Ubuntu -u root bash -c 'ls /mnt/c/runs | grep READY'"
        ));
        assert!(is_polling_or_readonly_command(
            "while ! test -e DONE; do sleep 2; done"
        ));
        assert!(!is_polling_or_readonly_command("cmake --build build -j1"));
        assert!(!is_polling_or_readonly_command(
            "wsl -d Ubuntu -u root bash -c 'ninja -C build -j1'"
        ));
    }

    #[test]
    fn loop_guard_blocks_third_identical_failure_and_resets_on_edit() {
        let cid = format!("test-loop-guard-{}", std::process::id());
        let sf = state_path_for_agent(&cid, None);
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
            agent_id: String::new(),
            is_subagent: false,
            tool_call: Some(HookToolCall {
                name: "run_command".into(),
                args: json!({"CommandLine": "cargo test"}),
            }),
        };

        // Fail twice with identical error
        handle_post_tool_use(&make_run("exit status 1"), &cfg);
        handle_post_tool_use(&make_run("exit status 1"), &cfg);

        // 3rd identical attempt should be denied with bypass explanation
        let pre = handle_pre_tool_use(&make_run(""), &cfg);
        assert_eq!(pre["decision"], "deny");
        let reason = pre["reason"].as_str().unwrap();
        assert!(reason.contains("TOKENCRUNCH_LOOP_GUARD=0"));

        // Output changed between failures -> must NOT trip loop guard!
        handle_post_tool_use(&make_run("error A at line 10"), &cfg);
        handle_post_tool_use(&make_run("error B at line 42"), &cfg);
        let pre_changed = handle_pre_tool_use(&make_run(""), &cfg);
        assert_eq!(pre_changed["decision"], "allow");

        // Fail twice identically, then edit_file resets streak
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
            agent_id: String::new(),
            is_subagent: false,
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
    fn repeat_read_guard_blocks_once_allows_retry_and_detects_same_second_content_change() {
        let cid = format!("test-repeat-read-{}", std::process::id());
        let sf = state_path_for_agent(&cid, None);
        let _ = fs::remove_file(&sf);
        let tmp_file = std::env::temp_dir().join(format!("tc_rr_{}.rs", std::process::id()));
        fs::write(&tmp_file, "fn line_v1() {}\n".repeat(400)).unwrap();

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
            agent_id: String::new(),
            is_subagent: false,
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

        // Same-length, same-second overwrite on disk (different content hash!) -> MUST be allowed!
        fs::write(&tmp_file, "fn line_v2() {}\n".repeat(400)).unwrap();
        assert_eq!(
            handle_pre_tool_use(&make_read(16), &cfg)["decision"],
            "allow",
            "modified file with same length/mtime must NEVER be blocked as repeat read"
        );

        let _ = fs::remove_file(&sf);
        let _ = fs::remove_file(&tmp_file);
    }

    #[test]
    fn acceptance_ten_parallel_subagents_polling_30_simulated_minutes_zero_false_blocks() {
        let base_sid = format!("acc-poll-10x-{}", std::process::id());
        let mut handles = Vec::new();
        for worker in 0..10 {
            let sid = base_sid.clone();
            handles.push(std::thread::spawn(move || {
                let agent_id = format!("builder-{worker}");
                let sf = state_path_for_agent(&sid, Some(&agent_id));
                let _ = fs::remove_file(&sf);
                let cfg = Config {
                    enable_cmd_distill: true,
                    enable_loop_guard: true,
                    loop_guard_max_failures: 2,
                    loop_guard_allow_patterns: vec![r"my_custom_poll_script\.sh".to_string()],
                    ..Default::default()
                };
                let poll_cmds = [
                    "wsl -d Ubuntu -u root bash -c 'test -e /mnt/c/work/READY'",
                    "wsl -d Ubuntu -u root bash -c 'grep RESULT /mnt/c/work/PROVE_RESULT.txt'",
                    "wsl -d Ubuntu -u root bash -c 'tail -3 /mnt/c/work/STATUS.txt'",
                    "MSYS_NO_PATHCONV=1 wsl -d Ubuntu -u root bash -c 'ls /mnt/c/work/out | grep READY'",
                    "wsl -d Ubuntu -u root bash /mnt/c/work/my_custom_poll_script.sh",
                ];
                // 60 iterations * 30s = 30 simulated minutes per subagent across 10 parallel subagents
                for iter in 0..60 {
                    let cmd = poll_cmds[iter % poll_cmds.len()];
                    let pre_payload = ClaudeHookInput {
                        hook_event_name: "PreToolUse".into(),
                        session_id: sid.clone(),
                        tool_name: "Bash".into(),
                        tool_input: json!({"command": cmd}),
                        subagent_id: agent_id.clone(),
                        is_subagent: true,
                        ..Default::default()
                    };
                    let pre_out = handle_claude_pre_tool_use(&pre_payload, &cfg);
                    let decision = pre_out
                        .get("hookSpecificOutput")
                        .and_then(|h| h.get("permissionDecision"))
                        .and_then(|d| d.as_str());
                    assert_ne!(
                        decision,
                        Some("deny"),
                        "worker {worker} iter {iter} got false loop-guard block on `{cmd}`: {pre_out}"
                    );

                    // Simulate exit code 1 ("not found yet") every single poll
                    let post_payload = ClaudeHookInput {
                        hook_event_name: "PostToolUse".into(),
                        session_id: sid.clone(),
                        tool_name: "Bash".into(),
                        tool_input: json!({"command": cmd}),
                        tool_response: json!({"exitCode": 1, "stdout": "", "stderr": ""}),
                        subagent_id: agent_id.clone(),
                        is_subagent: true,
                        ..Default::default()
                    };
                    handle_claude_post_tool_use(&post_payload, &cfg);
                }
                let _ = fs::remove_file(&sf);
            }));
        }
        for h in handles {
            h.join().expect("subagent thread panicked");
        }
    }

    #[test]
    fn acceptance_read_3000_line_file_edit_and_reread_gets_full_current_file_each_time() {
        let sid = format!("acc-read3k-{}", std::process::id());
        let sf = state_path_for_agent(&sid, Some("builder-1"));
        let _ = fs::remove_file(&sf);

        let dir = std::env::temp_dir().join(format!("tc_read3k_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("solver_core.cpp");
        let mut v1 = String::new();
        for i in 1..=3000 {
            v1.push_str(&format!("int compute_step_{i}(int x) {{ return x + {i}; }}\n"));
        }
        fs::write(&file, &v1).unwrap();

        // Default config: read narrowing is OFF by default, repeat-read guard is hash-verified
        let cfg = Config::default();
        assert!(!cfg.enable_read_narrow);
        assert_eq!(cfg.read_narrow_min_lines, 2000);

        let read_req = || ClaudeHookInput {
            hook_event_name: "PreToolUse".into(),
            session_id: sid.clone(),
            tool_name: "Read".into(),
            tool_input: json!({"file_path": file.display().to_string()}),
            subagent_id: "builder-1".into(),
            is_subagent: true,
            ..Default::default()
        };

        // 1. First read: must NOT be narrowed (no offset/limit injected) and must NOT be denied
        let r1 = handle_claude_pre_tool_use(&read_req(), &cfg);
        assert!(r1.get("hookSpecificOutput").is_none(), "first full read should pass untouched: {r1}");

        // 2. Edit the 3,000-line file (same second, same byte length!) and emit PostToolUse Edit
        let v2 = v1.replace("compute_step_1500", "compute_flux_1500");
        assert_eq!(v1.len(), v2.len());
        fs::write(&file, &v2).unwrap();

        let edit_post = ClaudeHookInput {
            hook_event_name: "PostToolUse".into(),
            session_id: sid.clone(),
            tool_name: "Edit".into(),
            tool_input: json!({"file_path": file.display().to_string()}),
            subagent_id: "builder-1".into(),
            is_subagent: true,
            ..Default::default()
        };
        handle_claude_post_tool_use(&edit_post, &cfg);

        // 3. Re-read after edit: MUST pass untouched (full current file, no repeat-read block, no narrowing)
        let r2 = handle_claude_pre_tool_use(&read_req(), &cfg);
        assert!(r2.get("hookSpecificOutput").is_none(), "post-edit full read must pass untouched: {r2}");

        // 4. Even if edited externally (no Edit tool hook!) within the same second, hash mismatch allows full read!
        let v3 = v2.replace("compute_step_2500", "compute_flux_2500");
        fs::write(&file, &v3).unwrap();
        let r3 = handle_claude_pre_tool_use(&read_req(), &cfg);
        assert!(r3.get("hookSpecificOutput").is_none(), "external same-second edit must bypass repeat-read via hash: {r3}");

        // 5. Even if user opted into enable_read_narrow=true, recently edited file STILL gets full file!
        let cfg_narrow = Config {
            enable_read_narrow: true,
            ..Default::default()
        };
        let v4 = v3.replace("compute_step_2900", "compute_flux_2900");
        fs::write(&file, &v4).unwrap();
        let r4 = handle_claude_pre_tool_use(&read_req(), &cfg_narrow);
        assert!(r4.get("hookSpecificOutput").is_none(), "recently edited file must never be narrowed: {r4}");

        let _ = fs::remove_file(&sf);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_background_bash_is_not_wrapped() {
        let sid = format!("bg-hook-{}", std::process::id());
        let sf = state_path_for_agent(&sid, None);
        let _ = fs::remove_file(&sf);
        let make = |session_id: &str, background: bool| ClaudeHookInput {
            hook_event_name: "PreToolUse".into(),
            session_id: session_id.into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command": "npm run dev", "run_in_background": background}),
            ..Default::default()
        };
        let distill_only = Config {
            enable_loop_guard: false,
            enable_repeat_read_guard: false,
            ..Default::default()
        };
        for cfg in [Config::default(), distill_only] {
            for session_id in [sid.as_str(), ""] {
                let fg = handle_claude_pre_tool_use(&make(session_id, false), &cfg);
                assert!(fg["hookSpecificOutput"]["updatedInput"]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("exec --spill")));
                let bg = handle_claude_pre_tool_use(&make(session_id, true), &cfg);
                assert_eq!(bg, json!({}), "background command must run unwrapped");
            }
        }
        let _ = fs::remove_file(&sf);
    }

    #[test]
    fn windows_msys_and_wsl_paths_in_claude_hook_json() {
        let sid = format!("win-hook-{}", std::process::id());
        let sf = state_path_for_agent(&sid, None);
        let _ = fs::remove_file(&sf);
        let cfg = Config::default();

        let payload = ClaudeHookInput {
            hook_event_name: "PreToolUse".into(),
            session_id: sid.clone(),
            cwd: r"C:\Users\dev\engine".into(),
            tool_name: "Bash".into(),
            tool_input: json!({
                "command": "MSYS_NO_PATHCONV=1 wsl -d Ubuntu -u root bash -c 'cmake --build /mnt/c/Users/dev/engine/build -j1'"
            }),
            ..Default::default()
        };
        let out = handle_claude_pre_tool_use(&payload, &cfg);
        let wrapped = out["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .expect("should wrap cmake build inside wsl");
        assert!(wrapped.contains("exec --spill"));
        assert!(wrapped.contains("cmake --build /mnt/c/Users/dev/engine/build -j1"));

        // Verify cross-shell path normalization equivalence
        assert_eq!(
            normalize_path_key(r"C:\Users\dev\engine\src\main.cpp"),
            normalize_path_key("/mnt/c/Users/dev/engine/src/main.cpp")
        );
        assert_eq!(
            normalize_path_key("/c/Users/dev/engine/src/main.cpp"),
            normalize_path_key("c:/Users/dev/engine/src/main.cpp")
        );
        let _ = fs::remove_file(&sf);
    }
}
