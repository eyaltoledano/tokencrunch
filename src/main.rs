mod anchors;
mod compact;
mod config;
mod distill;
mod hooks;
mod jev;
mod mcp;
mod metrics;
mod narrow;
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
use crate::distill::{distill_stdin, exec_and_distill, find_in_log_with_jev};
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
        "status" => run_status(&args[1..]),
        "stats" => run_stats(&args[1..]),
        "xray" => run_xray(&args[1..]),
        "enable" => run_toggle(&args[1..], true),
        "disable" => run_toggle(&args[1..], false),
        "train" => run_train(&args[1..]),
        "init" => run_init(&args[1..]),
        "doctor" => run_doctor(),
        "version" | "--version" | "-V" => {
            println!("agy-jev-compact {VERSION}");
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
            "usage: agy-jev-compact exec [--spill <path>] [--min-bytes <n>] [--conv <id>] -- <command>"
        );
        return ExitCode::from(2);
    }
    let cmd = if cmd_parts.len() == 1 {
        cmd_parts[0].clone()
    } else {
        cmd_parts.join(" ")
    };

    match exec_and_distill(&cmd, spill.as_deref(), min_bytes, conv_id.as_deref()) {
        Ok(code) => ExitCode::from((code & 0xff) as u8),
        Err(e) => {
            eprintln!("agy-jev-compact exec error: {e}");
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
            eprintln!("agy-jev-compact distill error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_query(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("usage: agy-jev-compact query <question> [--dir <path>] [--ext rs,ts] [--top N] [--no-jev] [files...]");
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
            "name": "jev_query",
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
        eprintln!("usage: agy-jev-compact find <log-path> <query> [--top <n>] [--jev]");
        return ExitCode::from(2);
    }
    let path = PathBuf::from(&args[0]);
    let mut top_k = 5usize;
    let mut use_jev = false;
    let mut query_parts: Vec<&str> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--top" && i + 1 < args.len() {
            if let Ok(n) = args[i + 1].parse::<usize>() {
                top_k = n.max(1);
            }
            i += 2;
        } else if args[i] == "--jev" {
            use_jev = true;
            i += 1;
        } else {
            query_parts.push(&args[i]);
            i += 1;
        }
    }
    let query = query_parts.join(" ");
    let cfg = Config::load(None);
    let client = if use_jev {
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
            eprintln!("agy-jev-compact find error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_compact(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!(
            "usage: agy-jev-compact compact <transcript-path|conversation-id> [--format auto|agy|claude|codex|pi] [--scorer hybrid|local|jev] [--anchors-out <path>] [--json]"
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
        eprintln!("TYPESAFE_API_KEY is not configured (use `--scorer local` for offline mode, or run `agy-jev-compact init`)");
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
            "agy-jev-compact: {pct}% reduction ({} -> {} chars) | {} calls ({} kept, {} truncated, {} dropped, {} pinned) | scored {} local + {} Jev | state ~{} tok ({}) in {} req ({}ms)",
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
        eprintln!("usage: agy-jev-compact status <transcript-path|conversation-id>");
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
    let m = metrics::summarize(conv_id);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&m).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    let label = conv_id.unwrap_or("all sessions");
    println!("agy-jev-compact savings ({label}):");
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
    println!("  Move 3 (Jev anchors): {} pass(es)", m.anchor_passes);
    println!("  Total prevented bloat: ~{} tokens saved", m.total_tokens_saved);
    ExitCode::SUCCESS
}

fn run_xray(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!(
            "usage: agy-jev-compact xray <transcript-path|conversation-id> [--top <n>] [--format auto|agy|claude|codex|pi] [--retune] [--force] [--json]\n       agy-jev-compact xray --retune --all [--sessions <n>] [--force] [--json]"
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
            eprintln!("xray --retune --all requires TYPESAFE_API_KEY (run `agy-jev-compact init`).");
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
        eprintln!("xray --retune requires TYPESAFE_API_KEY (run `agy-jev-compact init`).");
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
            let env_path = home.join(".gemini/config/agy-jev-compact.env");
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
            "usage: agy-jev-compact {} <conversation-id>  (or set ANTIGRAVITY_CONVERSATION_ID)",
            if enabled { "enable" } else { "disable" }
        );
        return ExitCode::from(2);
    }
    match config::set_conversation_override(&cid, enabled) {
        Ok(()) => {
            println!(
                "agy-jev-compact {} for conversation {cid}",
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

fn run_doctor() -> ExitCode {
    let cwd = env::current_dir().ok();
    let cfg = Config::load(cwd.as_deref());
    let conv_env = env::var("ANTIGRAVITY_CONVERSATION_ID").ok();
    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    let key_status = match config::resolve_api_key_with_source(cwd.as_deref()) {
        Some((_, src)) => format!("ok ({src})"),
        None => "missing (set TYPESAFE_API_KEY or add to ~/.gemini/config/agy-jev-compact.env)"
            .to_string(),
    };
    let data_dir = config::plugin_data_dir();
    let data_ok = std::fs::create_dir_all(&data_dir).is_ok();
    println!("agy-jev-compact doctor (v{VERSION})");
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
        "agy-jev-compact {VERSION} — Ultra-fast Rust context bloat reducer & Jev compactor for Antigravity\n\
         \n\
         USAGE:\n\
           agy-jev-compact hook                                      Run as Antigravity lifecycle hook (stdin JSON)\n\
           agy-jev-compact claude-hook | codex-hook                  Run as Claude Code or Codex Pre/PostToolUse hook\n\
           agy-jev-compact mcp                                       Start stdio Code-Mode MCP server (jev_query, code_exec)\n\
           agy-jev-compact exec [--spill <path>] [--min-bytes N] -- <cmd>\n\
                                                                     Run command and distill bulky output\n\
           agy-jev-compact distill [--spill <path>] [--min-bytes N]  Distill stdin stream (for Pi tool_result / pipes)\n\
           agy-jev-compact find <log-path> <query> [--top N] [--jev] BM25 (+ optional Jev rerank) log search\n\
           agy-jev-compact query <question> [--dir P] [--ext ...]    Code-Mode multi-file BM25 + Jev search\n\
           agy-jev-compact compact <path|conv-id> [--anchors-out P] [--json]\n\
                                                                     Score transcript with Jev & emit verbatim anchors\n\
           agy-jev-compact status <path|conv-id>                     O(1) token usage & tool-bloat report\n\
           agy-jev-compact stats [conv-id] [--json]                  Cumulative token savings report\n\
           agy-jev-compact xray <path|conv-id> [--top N] [--format] [--retune] [--force] [--json]\n\
                                                                     Rank heaviest tool calls & optionally audit/retune local weights\n\
           agy-jev-compact xray --retune --all [--sessions N]        Harvest recent agy/claude/codex/pi sessions & retune 128B weights\n\
           agy-jev-compact enable|disable [conv-id]                  Toggle hooks for a single conversation\n\
           agy-jev-compact train [--force] [--reset]                 Distill logged Jev scores into local 128B weights (or reset)\n\
           agy-jev-compact init [--api-key KEY] [--no-install]       Interactive setup & plugin install wizard\n\
           agy-jev-compact doctor                                    Verify binary, shell, key discovery, and config\n"
    );
}
