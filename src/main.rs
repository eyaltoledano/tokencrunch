mod anchors;
mod compact;
mod config;
mod distill;
mod hooks;
mod install;
mod jev;
mod mcp;
mod metrics;
mod narrow;
mod proxy;
mod rerank;
mod scorer;
mod transcript;
mod xray;

use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crate::anchors::write_anchors_artifact;
use crate::compact::{compact_with_mode, CompactOptions};
use crate::config::Config;
use crate::distill::{distill_stdin, exec_and_distill_with_agent, find_in_log_with_jev};
use crate::jev::JevClient;
use crate::scorer::{LocalScorerWeights, ScorerMode};
use crate::transcript::{
    discover_recent_transcripts, parse_any_transcript, read_latest_usage, resolve_transcript_path,
    TranscriptFormat,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_help();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "hook" => {
            hooks::run_hook();
            ExitCode::SUCCESS
        }
        "claude-hook" | "codex-hook" => {
            hooks::run_claude_hook();
            ExitCode::SUCCESS
        }
        "mcp" => {
            mcp::run_mcp_server();
            ExitCode::SUCCESS
        }
        "exec" => run_exec(&args[1..]),
        "distill" => run_distill(&args[1..]),
        "find" => run_find(&args[1..]),
        "query" => run_query(&args[1..]),
        "compact" => run_compact(&args[1..]),
        "prune-context" => run_prune_context(&args[1..]),
        "status" => run_status(&args[1..]),
        "stats" => run_stats(&args[1..]),
        "xray" => run_xray(&args[1..]),
        "enable" | "on" => run_toggle(&args[1..], true),
        "disable" | "off" => run_toggle(&args[1..], false),
        "mode" => run_mode(&args[1..]),
        "install" => match install::run_install(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("install: {e}");
                ExitCode::from(1)
            }
        },
        "uninstall" => match install::run_uninstall(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("uninstall: {e}");
                ExitCode::from(1)
            }
        },
        "proxy" => run_proxy(&args[1..]),
        "train" => run_train(&args[1..]),
        "model" => run_model(&args[1..]),
        "init" | "setup" => run_init(&args[1..]),
        "doctor" => run_doctor(),
        "version" | "--version" | "-V" => {
            println!("tokencrunch {VERSION}");
            ExitCode::SUCCESS
        }
        "help" | "--help" | "-h" => {
            print_help();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            print_help();
            ExitCode::from(2)
        }
    }
}

fn run_exec(args: &[String]) -> ExitCode {
    let mut spill: Option<PathBuf> = None;
    let mut min_bytes: usize = 4096;
    let mut conv_id: Option<String> = None;
    let mut agent_id: Option<String> = None;
    let mut i = 0;
    let mut cmd_parts: Vec<String> = Vec::new();

    while i < args.len() {
        match args[i].as_str() {
            "--spill" => {
                i += 1;
                if i < args.len() {
                    spill = Some(PathBuf::from(&args[i]));
                }
            }
            "--min-bytes" => {
                i += 1;
                if i < args.len() {
                    if let Ok(n) = args[i].parse::<usize>() {
                        min_bytes = n;
                    }
                }
            }
            "--conv" => {
                i += 1;
                if i < args.len() {
                    conv_id = Some(args[i].clone());
                }
            }
            "--agent" => {
                i += 1;
                if i < args.len() {
                    agent_id = Some(args[i].clone());
                }
            }
            "--" => {
                cmd_parts.extend_from_slice(&args[i + 1..]);
                break;
            }
            other => {
                cmd_parts.push(other.to_string());
            }
        }
        i += 1;
    }

    if cmd_parts.is_empty() {
        eprintln!(
            "usage: tokencrunch exec [--spill <path>] [--min-bytes <n>] [--conv <id>] [--agent <id>] -- <command>"
        );
        return ExitCode::from(2);
    }
    let cmd = if cmd_parts.len() == 1 {
        cmd_parts[0].clone()
    } else {
        cmd_parts.join(" ")
    };

    match exec_and_distill_with_agent(
        &cmd,
        spill.as_deref(),
        min_bytes,
        conv_id.as_deref(),
        agent_id.as_deref(),
    ) {
        Ok(code) => ExitCode::from((code & 0xff) as u8),
        Err(e) => {
            eprintln!("tokencrunch exec error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_distill(args: &[String]) -> ExitCode {
    let mut spill: Option<PathBuf> = None;
    let mut min_bytes: usize = 4096;
    let mut conv_id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--spill" if i + 1 < args.len() => {
                spill = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--min-bytes" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    min_bytes = n;
                }
                i += 2;
            }
            "--conv" if i + 1 < args.len() => {
                conv_id = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }
    match distill_stdin(spill.as_deref(), min_bytes, conv_id.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tokencrunch distill error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_query(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("usage: tokencrunch query <question> [--dir <path>] [--ext rs,ts] [--top N] [--no-jev] [files...]");
        return ExitCode::from(2);
    }
    let question = &args[0];
    let mut dir: Option<String> = None;
    let mut ext: Option<String> = None;
    let mut top_k = 5usize;
    let mut use_jev = true;
    let mut paths: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" if i + 1 < args.len() => {
                dir = Some(args[i + 1].clone());
                i += 2;
            }
            "--ext" if i + 1 < args.len() => {
                ext = Some(args[i + 1].clone());
                i += 2;
            }
            "--top" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    top_k = n.max(1);
                }
                i += 2;
            }
            "--no-jev" => {
                use_jev = false;
                i += 1;
            }
            other => {
                paths.push(other.to_string());
                i += 1;
            }
        }
    }
    if dir.is_none() && paths.is_empty() {
        dir = Some(".".to_string());
    }
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "crunch_query",
            "arguments": {
                "question": question,
                "dir": dir,
                "ext": ext,
                "paths": paths,
                "top_k": top_k,
                "use_jev": use_jev
            }
        }
    });
    match mcp::handle_jsonrpc(&req) {
        Some(resp) => {
            if let Some(txt) = resp
                .get("result")
                .and_then(|r| r.get("content"))
                .and_then(|c| c.get(0))
                .and_then(|b| b.get("text"))
                .and_then(|t| t.as_str())
            {
                print!("{txt}");
                if resp
                    .get("result")
                    .and_then(|r| r.get("isError"))
                    .and_then(|e| e.as_bool())
                    .unwrap_or(false)
                {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            } else {
                eprintln!("query failed");
                ExitCode::from(1)
            }
        }
        None => ExitCode::from(1),
    }
}

fn run_find(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!("usage: tokencrunch find <log-file|dir> <query> [--top <n>] [--ext rs,ts] [--jev|--local]");
        return ExitCode::from(2);
    }
    let path = PathBuf::from(&args[0]);
    let mut top_k = 5usize;
    let mut use_jev: Option<bool> = None;
    let mut ext: Option<String> = None;
    let mut query_parts: Vec<&str> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--top" && i + 1 < args.len() {
            if let Ok(n) = args[i + 1].parse::<usize>() {
                top_k = n.max(1);
            }
            i += 2;
        } else if args[i] == "--ext" && i + 1 < args.len() {
            ext = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--jev" {
            use_jev = Some(true);
            i += 1;
        } else if args[i] == "--local" || args[i] == "--no-jev" {
            use_jev = Some(false);
            i += 1;
        } else {
            query_parts.push(&args[i]);
            i += 1;
        }
    }
    let query = query_parts.join(" ");

    // Unified search: if arg 1 is a directory, run Code Mode multi-file query directly!
    if path.is_dir() {
        let mut q_args = vec![query, "--dir".to_string(), args[0].clone(), "--top".to_string(), top_k.to_string()];
        if let Some(e) = ext {
            q_args.push("--ext".to_string());
            q_args.push(e);
        }
        if use_jev == Some(false) {
            q_args.push("--no-jev".to_string());
        }
        return run_query(&q_args);
    }

    let cfg = Config::load(None);
    let client = if use_jev.unwrap_or(false) {
        cfg.api_key
            .as_ref()
            .map(|k| JevClient::new(k.clone(), Some(cfg.model.clone()), Some(cfg.base_url.clone())))
    } else {
        None
    };
    let asker: Option<&dyn jev::JevAsker> = client.as_ref().map(|c| c as &dyn jev::JevAsker);

    match find_in_log_with_jev(&path, &query, top_k, asker, cfg.keep_threshold) {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tokencrunch find error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_compact(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!(
            "usage: tokencrunch compact <transcript-path|conversation-id> [--format auto|agy|claude|codex|pi] [--scorer hybrid|local|jev] [--anchors-out <path>] [--json]"
        );
        return ExitCode::from(2);
    }
    let target = &args[0];
    let mut anchors_out: Option<PathBuf> = None;
    let mut fmt = TranscriptFormat::Auto;
    let mut scorer_override: Option<ScorerMode> = None;
    let mut as_json = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--anchors-out" if i + 1 < args.len() => {
                anchors_out = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--format" if i + 1 < args.len() => {
                fmt = TranscriptFormat::parse_flag(&args[i + 1]);
                i += 2;
            }
            "--scorer" if i + 1 < args.len() => {
                scorer_override = Some(ScorerMode::parse_str(&args[i + 1]));
                i += 2;
            }
            "--local" => {
                scorer_override = Some(ScorerMode::Local);
                i += 1;
            }
            "--hybrid" => {
                scorer_override = Some(ScorerMode::Hybrid);
                i += 1;
            }
            "--jev" => {
                scorer_override = Some(ScorerMode::Jev);
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let path = match resolve_transcript_path(target) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };

    let cfg = Config::load(None);
    let mode = scorer_override.unwrap_or_else(|| ScorerMode::parse_str(&cfg.scorer_mode));
    if mode == ScorerMode::Jev && cfg.api_key.is_none() {
        eprintln!("TYPESAFE_API_KEY is not configured (use `--scorer local` for offline mode, or run `tokencrunch init`)");
        return ExitCode::from(1);
    }

    let (messages, _) = match parse_any_transcript(&path, fmt, None) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("parse error: {e}");
            return ExitCode::from(1);
        }
    };

    let usage_tokens = read_latest_usage(&path)
        .map(|u| u.total_context_tokens)
        .unwrap_or(0);

    let client = cfg
        .api_key
        .as_ref()
        .map(|k| JevClient::new(k.clone(), Some(cfg.model.clone()), Some(cfg.base_url.clone())));
    let asker: Option<&dyn jev::JevAsker> = client.as_ref().map(|c| c as &dyn jev::JevAsker);
    let opts = CompactOptions {
        goal: String::new(),
        keep_threshold: cfg.keep_threshold,
        preserve_recent_messages: cfg.preserve_recent_messages,
        max_state_tokens: cfg.max_state_tokens,
        max_request_tokens: cfg.max_request_tokens,
        truncate_head_chars: cfg.truncate_head_chars,
    };

    let result = match compact_with_mode(&messages, asker, &opts, mode) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("compaction error: {e}");
            return ExitCode::from(1);
        }
    };

    if let Some(ref out_p) = anchors_out {
        if let Err(e) = write_anchors_artifact(&result, &messages, out_p, usage_tokens) {
            eprintln!("anchors error: {e}");
            return ExitCode::from(1);
        }
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
    } else {
        let pct = (result.stats.reduction_ratio() * 100.0).round() as usize;
        println!(
            "tokencrunch: {pct}% reduction ({} -> {} chars) | {} calls ({} kept, {} truncated, {} dropped, {} pinned) | scored {} local + {} Jev | state ~{} tok ({}) in {} req ({}ms)",
            result.stats.chars_before,
            result.stats.chars_after,
            result.stats.calls,
            result.stats.kept,
            result.stats.results_dropped,
            result.stats.calls_dropped,
            result.stats.pinned,
            result.stats.local_resolved,
            result.stats.jev_resolved,
            result.stats.state_tokens,
            result.stats.state_stage,
            result.stats.requests,
            result.stats.ms,
        );
        if let Some(ref out_p) = anchors_out {
            println!("Anchors written to: {}", out_p.display());
            println!(
                "Run in-place: /compact Preserve all verbatim findings, file paths, commands, and errors from {}",
                out_p.display()
            );
        }
    }

    ExitCode::SUCCESS
}

fn run_status(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("usage: tokencrunch status <transcript-path|conversation-id>");
        return ExitCode::from(2);
    }
    let path = match resolve_transcript_path(&args[0]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let cfg = Config::load(None);
    let usage = read_latest_usage(&path);
    let (msgs, _) = parse_any_transcript(&path, TranscriptFormat::Auto, None).unwrap_or((Vec::new(), TranscriptFormat::Agy));
    let total_tool_chars: usize = msgs
        .iter()
        .flat_map(|m| m.tool_results.iter())
        .map(|r| r.text.len())
        .sum();
    let total_chars: usize = msgs.iter().map(compact::message_chars).sum();
    let tool_pct = if total_chars > 0 {
        (total_tool_chars * 100) / total_chars
    } else {
        0
    };

    if let Some(u) = usage {
        println!(
            "tokens: {} (input={}, cache_read={}, output={}) | threshold: {} | model: {}",
            u.total_context_tokens,
            u.input_tokens,
            u.cache_read_tokens,
            u.output_tokens,
            cfg.compact_at_tokens,
            u.model
        );
    } else {
        println!("tokens: (no PLANNER_RESPONSE found yet)");
    }
    println!(
        "messages: {} | chars: {} | tool outputs: {} ({}% of chars) | api_key: {}",
        msgs.len(),
        total_chars,
        total_tool_chars,
        tool_pct,
        if cfg.api_key.is_some() {
            "configured"
        } else {
            "missing"
        }
    );
    ExitCode::SUCCESS
}

fn run_stats(args: &[String]) -> ExitCode {
    let conv_id = args.first().map(|s| s.as_str()).filter(|s| !s.starts_with('-'));
    let as_json = args.iter().any(|a| a == "--json");
    let show_by_agent = args.iter().any(|a| a == "--by-agent");
    let m = metrics::summarize(conv_id);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&m).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    let label = conv_id.unwrap_or("all sessions");
    println!("tokencrunch savings ({label}):");
    let cmd_pct = if m.cmd_raw_bytes > 0 {
        (m.cmd_raw_bytes.saturating_sub(m.cmd_out_bytes) * 100) / m.cmd_raw_bytes
    } else {
        0
    };
    println!(
        "  Move 1 (cmd distill): {} cmd(s) · {:.1} KB -> {:.1} KB ({}% saved, ~{} tok)",
        m.cmd_distills,
        m.cmd_raw_bytes as f64 / 1024.0,
        m.cmd_out_bytes as f64 / 1024.0,
        cmd_pct,
        m.cmd_tokens_saved
    );
    println!(
        "  Move 2 (read narrow): {} read(s) · {} -> {} lines (~{} tok saved)",
        m.read_narrows, m.read_total_lines, m.read_kept_lines, m.read_tokens_saved
    );
    println!(
        "  Guards fired:         loop_guard={} | repeat_read_guard={} (~{} tok saved)",
        m.loop_guards_fired, m.repeat_reads_blocked, m.repeat_read_tokens_saved
    );
    println!(
        "  False-cut signals:    {} (command re-runs or direct spill-log reads after distillation)",
        m.false_cuts_suspected
    );
    if m.live_prune_passes > 0 {
        println!(
            "  Live pruning (Pi/Proxy): {} pass(es) (~{} tok saved)",
            m.live_prune_passes, m.live_prune_tokens_saved
        );
    }
    println!("  Move 3 (anchors):     {} pass(es)", m.anchor_passes);
    println!(
        "  Total prevented bloat: ~{} tokens saved (~{:.2} full 200k windows · ~${:.2} Sonnet/Pro · ~${:.2} Opus)",
        m.total_tokens_saved, m.est_context_windows_saved, m.est_usd_sonnet, m.est_usd_opus
    );
    if show_by_agent || m.by_agent.len() > 1 {
        println!("\n  Per-agent / subagent breakdown:");
        for (agent, am) in &m.by_agent {
            println!(
                "    {:<20} ~{:>7} tok saved | distills={:<4} loop_guards={:<3} repeat_reads={:<3} false_cuts={}",
                agent,
                am.total_tokens_saved,
                am.cmd_distills,
                am.loop_guards_fired,
                am.repeat_reads_blocked,
                am.false_cuts_suspected
            );
        }
    }
    ExitCode::SUCCESS
}

fn run_xray(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!(
            "usage: tokencrunch xray <transcript-path|conversation-id> [--top <n>] [--format auto|agy|claude|codex|pi] [--retune] [--force] [--json]\n       tokencrunch xray --retune --all [--sessions <n>] [--force] [--json]"
        );
        return ExitCode::from(2);
    }

    let mut target: Option<String> = None;
    let mut top_n = 10usize;
    let mut fmt = TranscriptFormat::Auto;
    let mut as_json = false;
    let mut retune = false;
    let mut all_sessions = false;
    let mut max_sessions = 8usize;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--top" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    top_n = n.max(1);
                }
                i += 2;
            }
            "--format" if i + 1 < args.len() => {
                fmt = TranscriptFormat::parse_flag(&args[i + 1]);
                i += 2;
            }
            "--sessions" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    max_sessions = n.clamp(1, 50);
                }
                i += 2;
            }
            "--retune" => {
                retune = true;
                i += 1;
            }
            "--all" => {
                all_sessions = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }

    if all_sessions {
        let cwd = env::current_dir().ok();
        let cfg = Config::load(cwd.as_deref());
        let Some(api_key) = cfg.api_key.as_deref() else {
            eprintln!("xray --retune --all requires TYPESAFE_API_KEY (run `tokencrunch init`).");
            return ExitCode::from(1);
        };
        let jev = JevClient::new(
            api_key.to_string(),
            Some(cfg.model.clone()),
            Some(cfg.base_url.clone()),
        );
        let paths = discover_recent_transcripts(max_sessions);
        if paths.is_empty() {
            eprintln!("no local transcripts found across Antigravity, Claude Code, Codex, or Pi.");
            return ExitCode::from(1);
        }

        let mut audits = Vec::new();
        for p in &paths {
            let Ok((messages, detected)) = parse_any_transcript(p, fmt, None) else {
                continue;
            };
            let label = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("transcript")
                .to_string();
            let fmt_str = format!("{detected:?}");
            match xray::audit_session_for_retune(&label, &fmt_str, &messages, &jev, 4) {
                Ok(audit) if audit.scored_calls > 0 => {
                    if !as_json {
                        println!(
                            "  [{:<6}] {:<32} {:>3} calls | Jev {:>3} keep / {:>3} drop | local agree {:>5.1}% (FD:{}, FK:{}) {}ms",
                            audit.format,
                            label.chars().take(32).collect::<String>(),
                            audit.scored_calls,
                            audit.jev_kept_calls,
                            audit.jev_dropped_calls,
                            audit.agreement_pct,
                            audit.false_drops,
                            audit.false_keeps,
                            audit.elapsed_ms,
                        );
                    }
                    audits.push(audit);
                }
                Ok(_) => {}
                Err(e) => {
                    if !as_json {
                        eprintln!("  skip {}: {e}", p.display());
                    }
                }
            }
        }

        let train_res = scorer::train_from_samples(force);
        if as_json {
            let payload = serde_json::json!({
                "sessions_scanned": paths.len(),
                "audits": audits,
                "train": train_res.as_ref().ok(),
                "train_error": train_res.as_ref().err(),
            });
            println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        } else {
            println!();
            match train_res {
                Ok(rep) => print!("{}", xray::render_train_report(&rep)),
                Err(e) => eprintln!("retune: {e}"),
            }
        }
        return ExitCode::SUCCESS;
    }

    let Some(target_str) = target else {
        eprintln!("xray requires a <transcript-path|conversation-id> (or pass --retune --all)");
        return ExitCode::from(2);
    };

    let path = match resolve_transcript_path(&target_str) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let (messages, detected) = match parse_any_transcript(&path, fmt, None) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("parse error: {e}");
            return ExitCode::from(1);
        }
    };
    let report = xray::build_xray(&messages, top_n);

    if !retune {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        } else {
            println!("[format: {:?}] {}", detected, xray::render_xray(&report));
        }
        return ExitCode::SUCCESS;
    }

    let cwd = env::current_dir().ok();
    let cfg = Config::load(cwd.as_deref());
    let Some(api_key) = cfg.api_key.as_deref() else {
        eprintln!("xray --retune requires TYPESAFE_API_KEY (run `tokencrunch init`).");
        return ExitCode::from(1);
    };
    let jev = JevClient::new(
        api_key.to_string(),
        Some(cfg.model.clone()),
        Some(cfg.base_url.clone()),
    );
    let fmt_str = format!("{detected:?}");
    let audit = match xray::audit_session_for_retune(&target_str, &fmt_str, &messages, &jev, 6) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("retune audit failed: {e}");
            return ExitCode::from(1);
        }
    };
    let train_res = scorer::train_from_samples(force);

    if as_json {
        let payload = serde_json::json!({
            "xray": report,
            "audit": audit,
            "train": train_res.as_ref().ok(),
            "train_error": train_res.as_ref().err(),
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("[format: {:?}] {}", detected, xray::render_xray(&report));
        println!("{}", xray::render_retune_audit(&audit));
        match train_res {
            Ok(rep) => print!("{}", xray::render_train_report(&rep)),
            Err(e) => eprintln!("retune: {e}"),
        }
    }
    ExitCode::SUCCESS
}

fn run_init(args: &[String]) -> ExitCode {
    let mut key_arg: Option<String> = None;
    let mut skip_install = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--api-key" if i + 1 < args.len() => {
                key_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--no-install" => {
                skip_install = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let cwd = env::current_dir().ok();
    let existing = config::resolve_api_key_with_source(cwd.as_deref());

    let api_key_to_write = if let Some(k) = key_arg {
        Some(k)
    } else if let Some((_, ref src)) = existing {
        println!("Found existing TYPESAFE_API_KEY ({src}).");
        None
    } else {
        print!("Enter TYPESAFE_API_KEY (or leave blank to skip Jev API features): ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        if io::stdin().read_line(&mut line).is_ok() {
            let trimmed = line.trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        } else {
            None
        }
    };

    if let Some(key) = api_key_to_write {
        if let Some(home) = config::home_dir() {
            let env_path = home.join(".gemini/config/tokencrunch.env");
            if let Some(parent) = env_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::write(&env_path, format!("TYPESAFE_API_KEY={key}\n")) {
                eprintln!("failed writing {}: {e}", env_path.display());
                return ExitCode::from(1);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o600));
            }
            println!("Saved key (0600) to {}", env_path.display());
        }
    }

    if !skip_install {
        // Locate plugin root containing plugin.json (either cwd or ancestor of current_exe)
        let plugin_root = env::current_dir()
            .ok()
            .filter(|d| d.join("plugin.json").is_file())
            .or_else(|| {
                env::current_exe().ok().and_then(|p| {
                    p.parent()
                        .and_then(|a| a.parent())
                        .and_then(|b| b.parent())
                        .filter(|d| d.join("plugin.json").is_file())
                        .map(PathBuf::from)
                })
            });

        if let Some(root) = plugin_root {
            println!("Installing plugin via `agy plugin install {}`...", root.display());
            match Command::new("agy")
                .args(["plugin", "install", &root.display().to_string()])
                .status()
            {
                Ok(st) if st.success() => println!("Plugin installed."),
                Ok(st) => eprintln!("`agy plugin install` exited with {st}"),
                Err(e) => eprintln!("`agy` not found on PATH ({e}); skipping plugin install."),
            }
        }
    }

    println!();
    run_doctor()
}

fn run_toggle(args: &[String], enabled: bool) -> ExitCode {
    let cid = args
        .first()
        .cloned()
        .or_else(|| env::var("ANTIGRAVITY_CONVERSATION_ID").ok())
        .unwrap_or_default();
    if cid.trim().is_empty() {
        eprintln!(
            "usage: tokencrunch {} <conversation-id>  (or set ANTIGRAVITY_CONVERSATION_ID)",
            if enabled { "enable" } else { "disable" }
        );
        return ExitCode::from(2);
    }
    match config::set_conversation_override(&cid, enabled) {
        Ok(()) => {
            println!(
                "tokencrunch {} for conversation {cid}",
                if enabled { "ENABLED" } else { "DISABLED" }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

fn run_train(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--reset") {
        match LocalScorerWeights::reset() {
            Ok(Some(p)) => {
                println!("Removed custom weights ({}); reverted to built-in 128B defaults.", p.display());
                return ExitCode::SUCCESS;
            }
            Ok(None) => {
                println!("Already using built-in 128B default weights.");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("train --reset: {e}");
                return ExitCode::from(1);
            }
        }
    }
    let force = args.iter().any(|a| a == "--force");
    match scorer::train_from_samples(force) {
        Ok(rep) => {
            print!("{}", xray::render_train_report(&rep));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("train: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_model(args: &[String]) -> ExitCode {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            let st = rerank::status();
            println!("Local ONNX reranker: {}", st.repo);
            println!("  compiled_in:  {}", st.compiled_in);
            println!("  installed:    {}", st.installed);
            println!("  onnx_variant: {}", st.onnx_variant);
            println!("  cache_dir:    {}", st.dir.display());
            println!("  size_on_disk: {:.2} MB", st.total_bytes as f64 / 1e6);
            if !st.missing_files.is_empty() {
                println!("  missing:      {}", st.missing_files.join(", "));
                println!("  install via:  tokencrunch model pull");
            }
            ExitCode::SUCCESS
        }
        "pull" => {
            println!("Pulling {} ({})...", rerank::MODEL_REPO, rerank::onnx_remote_path());
            match rerank::pull_model(true) {
                Ok(st) => {
                    println!(
                        "Ready: {} ({:.2} MB) at {}",
                        st.repo,
                        st.total_bytes as f64 / 1e6,
                        st.dir.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("model pull failed: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "remove" | "rm" => match rerank::remove_model() {
            Ok(true) => {
                println!("Removed cached local model at {}", rerank::model_dir().display());
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("No cached local model found.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("model remove failed: {e}");
                ExitCode::from(1)
            }
        },
        "bench" => {
            let mut rr = match rerank::LocalReranker::load() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            // Quick sanity test if no transcript specified
            if args.len() < 2 {
                let query = "Fix NaN crash in src/solver.rs pressure projection step";
                let docs = vec![
                    "read_file src/solver.rs -> fn project_pressure() { if val.is_nan() { panic!(); } }".to_string(),
                    "run_command cargo test solver -> FAILED: thread panicked at src/solver.rs:142 NaN".to_string(),
                    "read_file README.md -> # Applied Manifold installation instructions and license".to_string(),
                    "run_command ls -la -> Cargo.toml src/ README.md assets/".to_string(),
                ];
                let t0 = std::time::Instant::now();
                match rr.score_pairs_detailed(query, &docs) {
                    Ok(scores) => {
                        println!(
                            "Ettin-17M local reranker sanity bench ({} pairs in {}ms):",
                            docs.len(),
                            t0.elapsed().as_millis()
                        );
                        for ((raw, prob), d) in scores.iter().zip(docs.iter()) {
                            println!("  raw={:>6.2}  prob={:.3}  {}", raw, prob, d);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("bench failed: {e}");
                        ExitCode::from(1)
                    }
                }
            } else {
                let target = &args[1];
                let path = match resolve_transcript_path(target) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::from(1);
                    }
                };
                let (messages, detected) = match parse_any_transcript(&path, TranscriptFormat::Auto, None) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("parse error: {e}");
                        return ExitCode::from(1);
                    }
                };
                let opts = CompactOptions::default();
                let calls = compact::collect_tool_calls(&messages, opts.preserve_recent_messages);
                let goal = compact::goal_from_messages(&messages);
                let unpinned: Vec<_> = calls.iter().filter(|c| !c.pinned).collect();
                let docs: Vec<String> = unpinned
                    .iter()
                    .map(|c| {
                        let inp = serde_json::to_string(&c.input).unwrap_or_default();
                        let preview: String = inp.chars().take(240).collect();
                        format!("{} {}", c.tool, preview)
                    })
                    .collect();

                let (ettin_probs, ettin_ms) = match rr.score_pairs_timed(&goal, &docs) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("ettin score failed: {e}");
                        return ExitCode::from(1);
                    }
                };
                println!(
                    "Ettin-17M vs Jev bench ([{:?}] {} unpinned calls):",
                    detected,
                    unpinned.len()
                );
                println!(
                    "  Ettin-17M: {}ms ({:.2} ms/call) | min={:.3} max={:.3} >=0.5: {}",
                    ettin_ms,
                    ettin_ms as f64 / unpinned.len().max(1) as f64,
                    ettin_probs.iter().cloned().fold(f64::INFINITY, f64::min),
                    ettin_probs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                    ettin_probs.iter().filter(|&&p| p >= 0.5).count(),
                );

                // Compare against Jev if key is present
                let cwd = env::current_dir().ok();
                let cfg = Config::load(cwd.as_deref());
                if let Some(api_key) = cfg.api_key {
                    let jev = JevClient::new(api_key, Some(cfg.model), Some(cfg.base_url));
                    if let Ok(comp) = compact_with_mode(&messages, Some(&jev), &opts, ScorerMode::Jev) {
                        let mut jev_map = std::collections::HashMap::new();
                        for d in &comp.decisions {
                            if d.reason != compact::CallReason::Pinned {
                                jev_map.insert(d.id.clone(), d.keep_call);
                            }
                        }
                        let mut pairs = Vec::new();
                        let mut agree = 0usize;
                        let mut fd = 0usize;
                        let mut fk = 0usize;
                        for (c, &ep) in unpinned.iter().zip(ettin_probs.iter()) {
                            if let Some(&jp) = jev_map.get(&c.id) {
                                pairs.push((ep, jp));
                                let ek = ep >= 0.5;
                                let jk = jp >= 0.5;
                                if ek == jk {
                                    agree += 1;
                                } else if !ek && jk {
                                    fd += 1;
                                } else {
                                    fk += 1;
                                }
                            }
                        }
                        let n = pairs.len().max(1);
                        println!(
                            "  Jev API:   {}ms ({} req) | agreement={:.1}% (FD:{}, FK:{}) | spearman={:.3}",
                            comp.stats.ms,
                            comp.stats.requests,
                            agree as f64 * 100.0 / n as f64,
                            fd,
                            fk,
                            spearman_corr(&pairs)
                        );
                    }
                }
                ExitCode::SUCCESS
            }
        }
        other => {
            eprintln!("unknown model subcommand: {other} (use status | pull | remove | bench)");
            ExitCode::from(2)
        }
    }
}

fn spearman_corr(pairs: &[(f64, f64)]) -> f64 {
    let n = pairs.len();
    if n < 2 {
        return 0.0;
    }
    let rank_vec = |vals: &[f64]| -> Vec<f64> {
        let mut idx: Vec<usize> = (0..vals.len()).collect();
        idx.sort_by(|&a, &b| vals[a].partial_cmp(&vals[b]).unwrap_or(std::cmp::Ordering::Equal));
        let mut ranks = vec![0.0; vals.len()];
        let mut i = 0;
        while i < vals.len() {
            let mut j = i;
            while j + 1 < vals.len() && (vals[idx[j + 1]] - vals[idx[i]]).abs() < 1e-12 {
                j += 1;
            }
            let avg_rank = (i + j) as f64 / 2.0 + 1.0;
            for k in i..=j {
                ranks[idx[k]] = avg_rank;
            }
            i = j + 1;
        }
        ranks
    };
    let xs: Vec<f64> = pairs.iter().map(|p| p.0).collect();
    let ys: Vec<f64> = pairs.iter().map(|p| p.1).collect();
    let rx = rank_vec(&xs);
    let ry = rank_vec(&ys);
    let mx = rx.iter().sum::<f64>() / n as f64;
    let my = ry.iter().sum::<f64>() / n as f64;
    let mut num = 0.0;
    let mut dx2 = 0.0;
    let mut dy2 = 0.0;
    for i in 0..n {
        let a = rx[i] - mx;
        let b = ry[i] - my;
        num += a * b;
        dx2 += a * a;
        dy2 += b * b;
    }
    let denom = (dx2 * dy2).sqrt();
    if denom > 0.0 { num / denom } else { 0.0 }
}

fn run_prune_context(args: &[String]) -> ExitCode {
    let mut keep_recent = 8usize;
    let mut min_result_chars = 300usize;
    let mut scorer_override: Option<ScorerMode> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--keep-recent" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    keep_recent = n.max(2);
                }
                i += 2;
            }
            "--min-chars" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    min_result_chars = n.max(64);
                }
                i += 2;
            }
            "--scorer" if i + 1 < args.len() => {
                scorer_override = Some(ScorerMode::parse_str(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let mut input = String::new();
    use std::io::Read;
    if io::stdin().read_to_string(&mut input).is_err() {
        return ExitCode::from(1);
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return ExitCode::from(2);
    }
    let mut raw_messages: Vec<serde_json::Value> = match serde_json::from_str(trimmed) {
        Ok(serde_json::Value::Array(arr)) => arr,
        Ok(serde_json::Value::Object(mut obj)) => match obj.remove("messages") {
            Some(serde_json::Value::Array(arr)) => arr,
            _ => return ExitCode::from(2),
        },
        _ => return ExitCode::from(2),
    };

    let cwd = env::current_dir().ok();
    let cfg = Config::load(cwd.as_deref());
    let mode = scorer_override.unwrap_or(ScorerMode::Local);
    let client = if mode != ScorerMode::Local {
        cfg.api_key
            .as_ref()
            .map(|k| JevClient::new(k.clone(), Some(cfg.model.clone()), Some(cfg.base_url.clone())))
    } else {
        None
    };
    let asker: Option<&dyn jev::JevAsker> = client.as_ref().map(|c| c as &dyn jev::JevAsker);

    match compact::prune_pi_context(
        &mut raw_messages,
        asker,
        mode,
        keep_recent,
        min_result_chars,
    ) {
        Ok(rep) => {
            if rep.pruned {
                let saved_tok = rep.chars_before.saturating_sub(rep.chars_after) / 4;
                metrics::record(
                    "pi",
                    &metrics::MetricEvent::LivePrune {
                        ts: metrics::now_unix(),
                        pruned_results: rep.pruned_results,
                        collapsed_edits: rep.collapsed_edits,
                        pruned_images: rep.pruned_images,
                        est_tokens_saved: saved_tok,
                    },
                );
            }
            let out = serde_json::json!({
                "pruned": rep.pruned,
                "pruned_results": rep.pruned_results,
                "collapsed_edits": rep.collapsed_edits,
                "pruned_images": rep.pruned_images,
                "chars_before": rep.chars_before,
                "chars_after": rep.chars_after,
                "elapsed_ms": rep.elapsed_ms,
                "messages": raw_messages,
            });
            println!("{}", serde_json::to_string(&out).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("prune-context: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_proxy(args: &[String]) -> ExitCode {
    let mut cfg = proxy::ProxyConfig::default();
    let mut port: u16 = 4789;
    let mut host = "127.0.0.1".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-p" if i + 1 < args.len() => {
                if let Ok(p) = args[i + 1].parse::<u16>() {
                    port = p;
                }
                i += 2;
            }
            "--host" if i + 1 < args.len() => {
                host = args[i + 1].clone();
                i += 2;
            }
            "--upstream" if i + 1 < args.len() => {
                cfg.upstream_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--prune-at" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    cfg.prune_at_tokens = n.max(10_000);
                }
                i += 2;
            }
            "--prune-step" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    cfg.prune_step_tokens = n.max(5_000);
                }
                i += 2;
            }
            "--keep-recent" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    cfg.keep_recent_messages = n.max(2);
                }
                i += 2;
            }
            "--scorer" if i + 1 < args.len() => {
                cfg.scorer_mode = ScorerMode::parse_str(&args[i + 1]);
                i += 2;
            }
            _ => i += 1,
        }
    }
    cfg.bind_addr = format!("{host}:{port}");
    match proxy::run_proxy_server(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("proxy: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_mode(args: &[String]) -> ExitCode {
    let Some(home) = config::home_dir() else {
        eprintln!("HOME / USERPROFILE not set");
        return ExitCode::from(1);
    };
    let write_local = args.iter().any(|a| a == "--local-repo" || a == "--project");
    let cfg_path = if write_local {
        env::current_dir()
            .unwrap_or_else(|_| home.clone())
            .join(".tokencrunch.json")
    } else {
        home.join(".gemini/config/tokencrunch.json")
    };
    let positional = args.iter().find(|a| !a.starts_with('-'));
    if positional.is_none() {
        let cfg = Config::load(None);
        let st = rerank::status();
        println!("Current scorer mode: {}", cfg.scorer_mode);
        println!(
            "  preset:          {}",
            cfg.preset.as_deref().unwrap_or("default")
        );
        println!(
            "  local Ettin-17M: {}",
            if st.installed { "installed" } else { "not downloaded (run `tokencrunch model pull`)" }
        );
        println!(
            "  TYPESAFE_API_KEY: {}",
            if cfg.api_key.is_some() { "configured" } else { "not set" }
        );
        println!("Switch with: tokencrunch mode local | hybrid | jev | distill-only [--project]");
        return ExitCode::SUCCESS;
    }

    let raw = positional.unwrap().to_ascii_lowercase();
    let mut obj: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    if raw == "distill-only" || raw == "distill_only" || raw == "safe" {
        obj.insert("preset".to_string(), serde_json::Value::String("distill-only".to_string()));
        obj.insert("enableCmdDistill".to_string(), serde_json::Value::Bool(true));
        obj.insert("enableReadNarrow".to_string(), serde_json::Value::Bool(false));
        obj.insert("enableLoopGuard".to_string(), serde_json::Value::Bool(false));
        obj.insert("enableRepeatReadGuard".to_string(), serde_json::Value::Bool(false));
        obj.insert("enableAutoAnchor".to_string(), serde_json::Value::Bool(false));
        if let Some(parent) = cfg_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&obj).unwrap_or_default(),
        ) {
            eprintln!("failed writing {}: {e}", cfg_path.display());
            return ExitCode::from(1);
        }
        println!("Enabled safe \"distill-only\" preset in {}", cfg_path.display());
        return ExitCode::SUCCESS;
    }

    let mode = match raw.as_str() {
        "local" | "offline" => "local",
        "hybrid" | "auto" => "hybrid",
        "jev" | "cloud" | "api" => "jev",
        other => {
            eprintln!("unknown mode '{other}' — use: local | hybrid | jev | distill-only");
            return ExitCode::from(2);
        }
    };

    obj.insert("scorerMode".to_string(), serde_json::Value::String(mode.to_string()));
    if let Some(parent) = cfg_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&obj).unwrap_or_default(),
    ) {
        eprintln!("failed writing {}: {e}", cfg_path.display());
        return ExitCode::from(1);
    }
    println!("Set scorerMode = \"{mode}\" in {}", cfg_path.display());

    if (mode == "local" || mode == "hybrid") && !rerank::status().installed {
        println!("Local Ettin-17M ONNX model not cached yet — pulling (~21 MB)...");
        if let Err(e) = rerank::pull_model(true) {
            eprintln!("model pull skipped ({e}); will use 128B structural scorer until pulled.");
        }
    }
    if mode == "jev" && Config::load(None).api_key.is_none() {
        eprintln!("Note: TYPESAFE_API_KEY is not set yet. Run `tokencrunch setup` to add it.");
    }
    ExitCode::SUCCESS
}

fn run_doctor() -> ExitCode {
    let cwd = env::current_dir().ok();
    let cfg = Config::load(cwd.as_deref());
    let conv_env = env::var("ANTIGRAVITY_CONVERSATION_ID").ok();
    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    let key_status = match config::resolve_api_key_with_source(cwd.as_deref()) {
        Some((_, src)) => format!("ok ({src})"),
        None => "missing (set TYPESAFE_API_KEY or add to ~/.gemini/config/tokencrunch.env)"
            .to_string(),
    };
    let data_dir = config::plugin_data_dir();
    let data_ok = std::fs::create_dir_all(&data_dir).is_ok();
    println!("tokencrunch doctor (v{VERSION})");
    println!("  binary:          {exe}");
    println!("  shell:           {}", distill::resolve_shell());
    println!("  api_key:         {key_status}");
    let weights = LocalScorerWeights::load();
    println!("  model / url:     {} @ {}", cfg.model, cfg.base_url);
    println!(
        "  scorer:          {} (local weights: {})",
        cfg.scorer_mode,
        if weights.trained_samples > 0 {
            format!("distilled from {} Jev samples", weights.trained_samples)
        } else {
            "built-in 128B defaults".to_string()
        }
    );
    let st = rerank::status();
    println!(
        "  local_onnx:      {} ({})",
        st.repo,
        if st.installed {
            format!("installed, {:.1} MB", st.total_bytes as f64 / 1e6)
        } else if st.compiled_in {
            "not downloaded (run `tokencrunch model pull`)".to_string()
        } else {
            "disabled at compile time".to_string()
        }
    );
    println!(
        "  session_active:  {} (optInOnly={})",
        cfg.is_active_for_session(conv_env.as_deref()),
        cfg.opt_in_only
    );
    println!(
        "  threshold:       {} tokens (renotify +{})",
        cfg.compact_at_tokens, cfg.renotify_step_tokens
    );
    println!(
        "  moves:           cmd_distill={} (>={}B) | read_narrow={} (>={} lines) | auto_anchor={} | loop_guard={} (max {})",
        cfg.enable_cmd_distill,
        cfg.cmd_distill_min_bytes,
        cfg.enable_read_narrow,
        cfg.read_narrow_min_lines,
        cfg.enable_auto_anchor,
        cfg.enable_loop_guard,
        cfg.loop_guard_max_failures
    );
    println!(
        "  data_dir:        {} ({})",
        data_dir.display(),
        if data_ok { "writable" } else { "NOT writable" }
    );
    ExitCode::SUCCESS
}

fn print_help() {
    println!(
        "tokencrunch {VERSION} — Fast Rust context optimizer & offline/Jev compactor\n\
         \n\
         EVERYDAY COMMANDS:\n\
           install [all|agy|claude|codex|pi|omp|skills] [--scope user|project|local]\n\
                                               Hot-install hooks with automatic backups (reversible via `uninstall`)\n\
           mode [local|hybrid|jev|distill-only] [--project]\n\
                                               Switch scorer mode or enable the safe distill-only preset\n\
           setup [--api-key KEY]               Save TYPESAFE_API_KEY (0600) & run doctor\n\
           doctor                              Health check (binary, mode, local model, API key, config)\n\
           stats [conv-id] [--by-agent] [--json]\n\
                                               Per-session & per-subagent tokens saved, guard fires, & false-cut signals\n\
           xray <conv-id|path> [--retune]      Rank heaviest tool calls across agy/claude/codex/pi (add --retune --all)\n\
           find <log|dir> \"<query>\" [--jev]    Search a spilled log OR directory (BM25 + Ettin-17M offline / Jev)\n\
           compact <conv-id|path> [--local|--hybrid|--jev] [--anchors-out P]\n\
                                               Score transcript & write verbatim anchors for in-place /compact\n\
           proxy [--port 4789] [--upstream U]  Cache-aware local HTTP proxy for live Anthropic/OpenAI pruning\n\
           on | off [conv-id]                  Enable or disable hooks for one conversation (aliases: enable/disable)\n\
         \n\
         ADVANCED & INTERNAL PLUMBING:\n\
           stats [conv-id] | status <id|path>  Cumulative token savings & O(1) tail usage\n\
           model status|pull|remove|bench [id] Manage & benchmark local Ettin-17M INT8 ONNX model\n\
           train [--force] [--reset]           Distill logged Jev scores into 128B local weights\n\
           query \"<q>\" [--dir P] [--no-jev]    Direct alias for multi-file `find <dir> \"<q>\"`\n\
           hook | claude-hook | codex-hook     Lifecycle hook entrypoints (Antigravity, Claude Code, Codex)\n\
           mcp                                 Stdio Code Mode MCP server (`crunch_query`, `code_exec`)\n\
           exec | distill | prune-context      Stream distiller & Pi live `context` pruner\n"
    );
}
