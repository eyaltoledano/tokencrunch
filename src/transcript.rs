use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::compact::{Message, Role, ToolResult, ToolUse};
use crate::config::{home_dir, plugin_data_dir};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptUsage {
    pub step_index: usize,
    pub input_tokens: usize,
    pub cache_read_tokens: usize,
    pub output_tokens: usize,
    pub total_context_tokens: usize,
    pub model: String,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Deserialize)]
struct RawTranscriptLine {
    #[serde(default)]
    step_index: usize,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    input_tokens: Option<usize>,
    #[serde(default)]
    cache_read_tokens: Option<usize>,
    #[serde(default)]
    output_tokens: Option<usize>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<RawToolCall>>,
}

/// O(1) tail-byte scan of `transcript.jsonl` to read the latest model invocation's token usage
/// without scanning the entire file.
pub fn read_latest_usage(transcript_path: &Path) -> Option<TranscriptUsage> {
    let mut file = File::open(transcript_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len == 0 {
        return None;
    }

    for window in [65_536u64, 262_144u64, 1_048_576u64] {
        let seek_pos = file_len.saturating_sub(window);
        if file.seek(SeekFrom::Start(seek_pos)).is_err() {
            return None;
        }
        let mut buf = Vec::with_capacity((file_len - seek_pos) as usize);
        if file.read_to_end(&mut buf).is_err() {
            return None;
        }
        // Zero-Vec reverse scan over byte lines; skip partial first line when seek_pos > 0
        let scan_slice = if seek_pos > 0 {
            match buf.iter().position(|&b| b == b'\n') {
                Some(nl) => &buf[nl + 1..],
                None => &buf[..0],
            }
        } else {
            &buf[..]
        };

        for raw_line in scan_slice.rsplit(|&b| b == b'\n') {
            if raw_line.is_empty() || !contains_bytes(raw_line, b"\"PLANNER_RESPONSE\"") {
                continue;
            }
            if let Ok(line) = std::str::from_utf8(raw_line) {
                if let Ok(parsed) = serde_json::from_str::<RawTranscriptLine>(line) {
                    if parsed.kind == "PLANNER_RESPONSE" {
                        let in_tok = parsed.input_tokens.unwrap_or(0);
                        let cache_tok = parsed.cache_read_tokens.unwrap_or(0);
                        let out_tok = parsed.output_tokens.unwrap_or(0);
                        return Some(TranscriptUsage {
                            step_index: parsed.step_index,
                            input_tokens: in_tok,
                            cache_read_tokens: cache_tok,
                            output_tokens: out_tok,
                            total_context_tokens: in_tok + cache_tok,
                            model: parsed.model.unwrap_or_default(),
                        });
                    }
                }
            }
        }
        if seek_pos == 0 {
            break;
        }
    }
    None
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// O(1) tail-byte scan to fetch up to `max_prompts` recent user messages when `lastUserInput`
/// is short/ambiguous (e.g., "fix it", "yes").
pub fn read_recent_user_prompts(transcript_path: &Path, max_prompts: usize) -> Vec<String> {
    let Ok(mut file) = File::open(transcript_path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let file_len = meta.len();
    if file_len == 0 {
        return Vec::new();
    }
    let seek_pos = file_len.saturating_sub(262_144);
    if file.seek(SeekFrom::Start(seek_pos)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((file_len - seek_pos) as usize);
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = if seek_pos > 0 {
        text.lines().skip(1).collect()
    } else {
        text.lines().collect()
    };
    let mut prompts: Vec<String> = Vec::new();
    for line in lines.into_iter().rev() {
        if !line.contains("\"USER_INPUT\"") {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<RawTranscriptLine>(line) {
            if parsed.kind == "USER_INPUT" {
                let cleaned = clean_user_content(parsed.content.as_deref().unwrap_or(""));
                if !cleaned.is_empty() {
                    prompts.push(cleaned);
                    if prompts.len() >= max_prompts {
                        break;
                    }
                }
            }
        }
    }
    prompts.reverse();
    prompts
}

/// Given a `transcript.jsonl` path, returns the sibling `transcript_full.jsonl` if present.
pub fn prefer_full_transcript(path: &Path) -> PathBuf {
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        let full = path.with_file_name("transcript_full.jsonl");
        if full.is_file() {
            return full;
        }
    }
    path.to_path_buf()
}

/// Resolves either a direct file path or a conversation UUID across Antigravity surfaces.
pub fn resolve_transcript_path(input: &str) -> Result<PathBuf, String> {
    let direct = PathBuf::from(input);
    if direct.is_file() {
        return Ok(prefer_full_transcript(&direct));
    }
    if let Some(home) = home_dir() {
        for app_dir in ["antigravity-cli", "antigravity", "antigravity-ide"] {
            let base = home
                .join(".gemini")
                .join(app_dir)
                .join("brain")
                .join(input)
                .join(".system_generated/logs");
            for fname in ["transcript_full.jsonl", "transcript.jsonl"] {
                let cand = base.join(fname);
                if cand.is_file() {
                    return Ok(cand);
                }
            }
        }
    }
    Err(format!("could not locate transcript for '{input}'"))
}

/// Discovers recent non-trivial local session transcripts across Antigravity, Claude Code,
/// Codex, and Pi, sorted newest-first. Used by `xray --retune --all` to harvest balanced
/// keep/drop examples across real sessions.
pub fn discover_recent_transcripts(max_files: usize) -> Vec<PathBuf> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();

    // 1. Antigravity CLI / App / IDE
    for app_dir in ["antigravity-cli", "antigravity", "antigravity-ide"] {
        let brain = home.join(".gemini").join(app_dir).join("brain");
        if let Ok(rd) = fs::read_dir(&brain) {
            for ent in rd.flatten() {
                let logs = ent.path().join(".system_generated/logs");
                let cand = {
                    let full = logs.join("transcript_full.jsonl");
                    if full.is_file() {
                        full
                    } else {
                        logs.join("transcript.jsonl")
                    }
                };
                push_if_transcript(&cand, &mut found);
            }
        }
    }

    // 2. Claude Code (~/.claude/projects/*/*.jsonl)
    collect_jsonl_recursive(&home.join(".claude/projects"), 3, &mut found);

    // 3. Codex (~/.codex/sessions/**/*.jsonl)
    collect_jsonl_recursive(&home.join(".codex/sessions"), 4, &mut found);

    // 4. Pi (~/.pi/agent/sessions/**/*.jsonl)
    collect_jsonl_recursive(&home.join(".pi/agent/sessions"), 3, &mut found);

    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(max_files).map(|(_, p)| p).collect()
}

fn push_if_transcript(path: &Path, out: &mut Vec<(std::time::SystemTime, PathBuf)>) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() < 4_096 || meta.len() > 15 * 1024 * 1024 {
        return;
    }
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    out.push((mtime, path.to_path_buf()));
}

fn collect_jsonl_recursive(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(std::time::SystemTime, PathBuf)>,
) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_jsonl_recursive(&p, depth - 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("agent-") {
                continue;
            }
            push_if_transcript(&p, out);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ParseCache {
    path: String,
    offset: u64,
    messages: Vec<Message>,
    pending_tool_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptFormat {
    Auto,
    Agy,
    Claude,
    Codex,
    Pi,
}

impl TranscriptFormat {
    pub fn parse_flag(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "agy" | "antigravity" => Self::Agy,
            "claude" | "claude-code" => Self::Claude,
            "codex" => Self::Codex,
            "pi" => Self::Pi,
            _ => Self::Auto,
        }
    }
}

/// Auto-detects Antigravity, Claude Code, Codex, or Pi JSONL format from the first few records
/// and parses into our unified `Message` representation.
pub fn parse_any_transcript(
    path: &Path,
    format: TranscriptFormat,
    conversation_id: Option<&str>,
) -> Result<(Vec<Message>, TranscriptFormat), String> {
    let target = prefer_full_transcript(path);
    let detected = match format {
        TranscriptFormat::Auto => detect_format(&target),
        other => other,
    };
    let msgs = match detected {
        TranscriptFormat::Claude => parse_claude_transcript(&target)?,
        TranscriptFormat::Codex => parse_codex_transcript(&target)?,
        TranscriptFormat::Pi => parse_pi_transcript(&target)?,
        TranscriptFormat::Agy | TranscriptFormat::Auto => {
            parse_agy_transcript(&target, conversation_id)?
        }
    };
    Ok((msgs, detected))
}

fn detect_format(path: &Path) -> TranscriptFormat {
    let Ok(file) = File::open(path) else {
        return TranscriptFormat::Agy;
    };
    let reader = BufReader::new(file);
    for line in reader.lines().take(25).flatten() {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let t = v.get("type").and_then(|x| x.as_str());
        if v.get("step_index").is_some()
            && matches!(t, Some("USER_INPUT" | "PLANNER_RESPONSE" | "GENERIC"))
        {
            return TranscriptFormat::Agy;
        }
        if t == Some("session") && v.get("version").is_some() {
            return TranscriptFormat::Pi;
        }
        if t == Some("message") && v.get("message").is_some() {
            return TranscriptFormat::Pi;
        }
        if matches!(
            t,
            Some("response_item" | "function_call" | "function_call_output")
        ) {
            return TranscriptFormat::Codex;
        }
        if v.get("message").is_some() && matches!(t, Some("user" | "assistant")) {
            return TranscriptFormat::Claude;
        }
    }
    TranscriptFormat::Agy
}

fn parse_pi_transcript(path: &Path) -> Result<Vec<Message>, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();

    for (line_idx, line) in reader.lines().enumerate() {
        let Ok(raw) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("message") {
            continue;
        }
        let Some(msg) = v.get("message") else {
            continue;
        };
        let role_str = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        match role_str {
            "user" | "assistant" => {
                let role = if role_str == "assistant" {
                    Role::Assistant
                } else {
                    Role::User
                };
                let mut text_parts: Vec<String> = Vec::new();
                let mut tool_uses: Vec<ToolUse> = Vec::new();
                match msg.get("content") {
                    Some(Value::String(s)) => text_parts.push(s.clone()),
                    Some(Value::Array(blocks)) => {
                        for b in blocks {
                            match b.get("type").and_then(|t| t.as_str()) {
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                        text_parts.push(t.to_string());
                                    }
                                }
                                Some("toolCall") => {
                                    let id = b
                                        .get("id")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    let name = b
                                        .get("name")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("tool")
                                        .to_string();
                                    let input = b
                                        .get("arguments")
                                        .cloned()
                                        .unwrap_or(Value::Null);
                                    if !id.is_empty() {
                                        tool_uses.push(ToolUse {
                                            tool_use_id: id,
                                            tool: name,
                                            input,
                                            text: None,
                                            is_error: false,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                let text = text_parts.join("\n");
                if !text.trim().is_empty() || !tool_uses.is_empty() {
                    messages.push(Message {
                        role,
                        text,
                        tool_uses,
                        tool_results: Vec::new(),
                        step_index: Some(line_idx),
                    });
                }
            }
            "toolResult" => {
                let id = msg
                    .get("toolCallId")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let is_error = msg
                    .get("isError")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let text = match msg.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                if !id.is_empty() {
                    let tr = ToolResult {
                        tool_use_id: id,
                        text,
                        is_error,
                    };
                    if let Some(last) = messages.last_mut() {
                        if last.role == Role::User
                            && last.text.is_empty()
                            && !last.tool_results.is_empty()
                        {
                            last.tool_results.push(tr);
                            continue;
                        }
                    }
                    messages.push(Message {
                        role: Role::User,
                        text: String::new(),
                        tool_uses: Vec::new(),
                        tool_results: vec![tr],
                        step_index: Some(line_idx),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(messages)
}

fn parse_claude_transcript(path: &Path) -> Result<Vec<Message>, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();

    for (line_idx, line) in reader.lines().enumerate() {
        let Ok(raw) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(kind) = v.get("type").and_then(|t| t.as_str()) else {
            continue;
        };
        if kind != "user" && kind != "assistant" {
            continue;
        }
        let Some(msg) = v.get("message") else {
            continue;
        };
        let role = if kind == "assistant" {
            Role::Assistant
        } else {
            Role::User
        };

        let mut text_parts: Vec<String> = Vec::new();
        let mut tool_uses: Vec<ToolUse> = Vec::new();
        let mut tool_results: Vec<ToolResult> = Vec::new();

        match msg.get("content") {
            Some(Value::String(s)) => text_parts.push(s.clone()),
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    match b.get("type").and_then(|t| t.as_str()) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                text_parts.push(t.to_string());
                            }
                        }
                        Some("tool_use") => {
                            let id = b
                                .get("id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            let name = b
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let input = b.get("input").cloned().unwrap_or(Value::Null);
                            if !id.is_empty() {
                                tool_uses.push(ToolUse {
                                    tool_use_id: id,
                                    tool: name,
                                    input,
                                    text: None,
                                    is_error: false,
                                });
                            }
                        }
                        Some("tool_result") => {
                            let id = b
                                .get("tool_use_id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            let is_error = b
                                .get("is_error")
                                .and_then(|x| x.as_bool())
                                .unwrap_or(false);
                            let txt = match b.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Array(arr)) => arr
                                    .iter()
                                    .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                _ => String::new(),
                            };
                            if !id.is_empty() {
                                tool_results.push(ToolResult {
                                    tool_use_id: id,
                                    text: txt,
                                    is_error,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        let text = text_parts.join("\n");
        if text.trim().is_empty() && tool_uses.is_empty() && tool_results.is_empty() {
            continue;
        }
        messages.push(Message {
            role,
            text,
            tool_uses,
            tool_results,
            step_index: Some(line_idx),
        });
    }
    Ok(messages)
}

fn parse_codex_transcript(path: &Path) -> Result<Vec<Message>, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();

    for (line_idx, line) in reader.lines().enumerate() {
        let Ok(raw) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let item = if v.get("type").and_then(|t| t.as_str()) == Some("response_item") {
            match v.get("payload") {
                Some(p) => p,
                None => continue,
            }
        } else {
            &v
        };
        match item.get("type").and_then(|t| t.as_str()) {
            Some("message") => {
                let role_str = item.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                if role_str != "user" && role_str != "assistant" {
                    continue;
                }
                let text = match item.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                if !text.trim().is_empty() {
                    messages.push(Message {
                        role: if role_str == "assistant" {
                            Role::Assistant
                        } else {
                            Role::User
                        },
                        text,
                        tool_uses: Vec::new(),
                        tool_results: Vec::new(),
                        step_index: Some(line_idx),
                    });
                }
            }
            Some("function_call") => {
                let id = item
                    .get("call_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let input = item
                    .get("arguments")
                    .and_then(|x| x.as_str())
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_else(|| item.get("arguments").cloned().unwrap_or(Value::Null));
                if !id.is_empty() {
                    messages.push(Message {
                        role: Role::Assistant,
                        text: String::new(),
                        tool_uses: vec![ToolUse {
                            tool_use_id: id,
                            tool: name,
                            input,
                            text: None,
                            is_error: false,
                        }],
                        tool_results: Vec::new(),
                        step_index: Some(line_idx),
                    });
                }
            }
            Some("function_call_output") => {
                let id = item
                    .get("call_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let output = item
                    .get("output")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                if !id.is_empty() {
                    let is_error = output.contains("Exit code: ") && !output.contains("Exit code: 0");
                    messages.push(Message {
                        role: Role::User,
                        text: String::new(),
                        tool_uses: Vec::new(),
                        tool_results: vec![ToolResult {
                            tool_use_id: id,
                            text: output,
                            is_error,
                        }],
                        step_index: Some(line_idx),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(messages)
}

/// Incrementally parses an Antigravity `transcript_full.jsonl` (or `transcript.jsonl`) into
/// paired `Message` entries, caching byte offset per conversation so repeated runs are O(delta).
pub fn parse_agy_transcript(
    path: &Path,
    conversation_id: Option<&str>,
) -> Result<Vec<Message>, String> {
    let target = prefer_full_transcript(path);
    let mut file =
        File::open(&target).map_err(|e| format!("failed to open {}: {e}", target.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("metadata failed: {e}"))?
        .len();

    let cache_path = conversation_id.map(|cid| {
        plugin_data_dir()
            .join("transcript-cache")
            .join(format!("{cid}.json"))
    });

    let mut offset = 0u64;
    let mut messages: Vec<Message> = Vec::new();
    let mut pending_tool_ids: Vec<String> = Vec::new();

    if let Some(ref cp) = cache_path {
        if let Ok(raw) = fs::read_to_string(cp) {
            if let Ok(cache) = serde_json::from_str::<ParseCache>(&raw) {
                if cache.path == target.display().to_string() && cache.offset <= file_len {
                    offset = cache.offset;
                    messages = cache.messages;
                    pending_tool_ids = cache.pending_tool_ids;
                }
            }
        }
    }

    if offset < file_len {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("seek failed: {e}"))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut consumed = offset;

        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("read failed: {e}"))?;
            if n == 0 {
                break;
            }
            // Only advance offset over complete newline-terminated records
            if !line.ends_with('\n') && consumed + (n as u64) < file_len {
                break;
            }
            consumed += n as u64;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<RawTranscriptLine>(trimmed) else {
                continue;
            };
            ingest_record(rec, &mut messages, &mut pending_tool_ids);
        }

        if let Some(ref cp) = cache_path {
            if let Some(parent) = cp.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let cache = ParseCache {
                path: target.display().to_string(),
                offset: consumed,
                messages: messages.clone(),
                pending_tool_ids,
            };
            if let Ok(json) = serde_json::to_string(&cache) {
                let _ = fs::write(cp, json);
            }
        }
    }

    Ok(messages)
}

fn ingest_record(
    rec: RawTranscriptLine,
    messages: &mut Vec<Message>,
    pending_tool_ids: &mut Vec<String>,
) {
    match rec.kind.as_str() {
        "USER_INPUT" => {
            pending_tool_ids.clear();
            let text = clean_user_content(rec.content.as_deref().unwrap_or(""));
            if !text.is_empty() {
                messages.push(Message {
                    role: Role::User,
                    text,
                    tool_uses: Vec::new(),
                    tool_results: Vec::new(),
                    step_index: Some(rec.step_index),
                });
            }
        }
        "PLANNER_RESPONSE" => {
            pending_tool_ids.clear();
            let text = rec.content.unwrap_or_default();
            let mut tool_uses = Vec::new();
            if let Some(calls) = rec.tool_calls {
                for (k, tc) in calls.into_iter().enumerate() {
                    let id = format!("s{}_{}", rec.step_index, k);
                    pending_tool_ids.push(id.clone());
                    tool_uses.push(ToolUse {
                        tool_use_id: id,
                        tool: tc.name,
                        input: tc.args,
                        text: None,
                        is_error: false,
                    });
                }
            }
            if !text.trim().is_empty() || !tool_uses.is_empty() {
                messages.push(Message {
                    role: Role::Assistant,
                    text,
                    tool_uses,
                    tool_results: Vec::new(),
                    step_index: Some(rec.step_index),
                });
            }
        }
        "CHECKPOINT" => {
            // Reset window on native checkpoint so Jev only scores post-checkpoint active history
            messages.clear();
            pending_tool_ids.clear();
            let text = rec.content.unwrap_or_default();
            if !text.trim().is_empty() {
                messages.push(Message {
                    role: Role::User,
                    text,
                    tool_uses: Vec::new(),
                    tool_results: Vec::new(),
                    step_index: Some(rec.step_index),
                });
            }
        }
        "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" | "ERROR_MESSAGE" | "TASK_BOUNDARY"
        | "NOTIFY_USER" => {
            // Non-tool metadata steps: ignore so pending_tool_ids never desyncs
        }
        _ => {
            // Tool result step (`GENERIC` or tool-specific step type)
            if !pending_tool_ids.is_empty() {
                let tool_id = pending_tool_ids.remove(0);
                let text = rec.content.unwrap_or_default();
                let is_error = rec.status.eq_ignore_ascii_case("ERROR")
                    || (text.contains("Command exited with code ")
                        && !text.contains("Command exited with code 0"));

                let tr = ToolResult {
                    tool_use_id: tool_id,
                    text,
                    is_error,
                };
                // Group consecutive tool results from the same planner turn into one User message
                if let Some(last) = messages.last_mut() {
                    if last.role == Role::User
                        && last.text.is_empty()
                        && !last.tool_results.is_empty()
                    {
                        last.tool_results.push(tr);
                        return;
                    }
                }
                messages.push(Message {
                    role: Role::User,
                    text: String::new(),
                    tool_uses: Vec::new(),
                    tool_results: vec![tr],
                    step_index: Some(rec.step_index),
                });
            }
        }
    }
}

fn clean_user_content(raw: &str) -> String {
    // Extract inner <USER_REQUEST>...</USER_REQUEST> when present
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim().to_string();
        }
    }
    raw.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_jsonl_and_reads_tail_usage() {
        let dir = std::env::temp_dir().join(format!("agy_jev_tr_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nFix failing test\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-high","input_tokens":12000,"cache_read_tokens":45000,"output_tokens":300,"tool_calls":[{"name":"read_file","args":{"Path":"src/a.rs"}},{"name":"run_command","args":{"CommandLine":"cargo test"}}]}"#,
            r#"{"step_index":2,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"hook notice"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","content":"fn main() {}"}"#,
            r#"{"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","content":"Command exited with code 1\nerror: boom"}"#,
        ];
        fs::write(&p, lines.join("\n") + "\n").unwrap();

        let usage = read_latest_usage(&p).expect("usage");
        assert_eq!(usage.total_context_tokens, 57_000);
        assert_eq!(usage.step_index, 1);

        let msgs = parse_agy_transcript(&p, None).unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].text, "Fix failing test");
        assert_eq!(msgs[1].tool_uses.len(), 2);
        assert_eq!(msgs[2].tool_results.len(), 2);
        assert!(!msgs[2].tool_results[0].is_error);
        assert!(msgs[2].tool_results[1].is_error);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_claude_and_codex_transcripts() {
        let dir = std::env::temp_dir().join(format!("agy_jev_multi_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let claude = dir.join("claude.jsonl");
        fs::write(
            &claude,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"Fix parser"}}"#, "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu1","name":"Read","input":{"file_path":"a.rs"}}]}}"#, "\n",
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"fn main(){}"}]}}"#, "\n"
            ),
        )
        .unwrap();
        let (cm, cf) = parse_any_transcript(&claude, TranscriptFormat::Auto, None).unwrap();
        assert_eq!(cf, TranscriptFormat::Claude);
        assert_eq!(cm.len(), 3);
        assert_eq!(cm[1].tool_uses[0].tool, "Read");
        assert_eq!(cm[2].tool_results[0].text, "fn main(){}");

        let codex = dir.join("codex.jsonl");
        fs::write(
            &codex,
            concat!(
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"Run tests"}}"#, "\n",
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{\"cmd\":\"cargo test\"}"}}"#, "\n",
                r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Exit code: 0\nok"}}"#, "\n"
            ),
        )
        .unwrap();
        let (xm, xf) = parse_any_transcript(&codex, TranscriptFormat::Auto, None).unwrap();
        assert_eq!(xf, TranscriptFormat::Codex);
        assert_eq!(xm.len(), 3);
        assert_eq!(xm[1].tool_uses[0].tool, "shell");
        assert!(!xm[2].tool_results[0].is_error);

        let pi = dir.join("pi.jsonl");
        fs::write(
            &pi,
            concat!(
                r#"{"type":"session","version":3,"id":"p1"}"#, "\n",
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"Check tests"}]}}"#, "\n",
                r#"{"type":"message","message":{"role":"assistant","content":[{"type":"toolCall","id":"tc1","name":"bash","arguments":{"command":"cargo test"}}]}}"#, "\n",
                r#"{"type":"message","message":{"role":"toolResult","toolCallId":"tc1","toolName":"bash","content":[{"type":"text","text":"ok"}],"isError":false}}"#, "\n"
            ),
        )
        .unwrap();
        let (pm, pf) = parse_any_transcript(&pi, TranscriptFormat::Auto, None).unwrap();
        assert_eq!(pf, TranscriptFormat::Pi);
        assert_eq!(pm.len(), 3);
        assert_eq!(pm[1].tool_uses[0].tool, "bash");
        assert_eq!(pm[2].tool_results[0].text, "ok");

        let _ = fs::remove_dir_all(&dir);
    }
}
