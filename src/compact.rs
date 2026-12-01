use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use crate::jev::{noul_answer, JevAsker, JevQuestions, NoulQuestion};
use crate::scorer::{
    extract_all_features, record_distill_samples, DistillSample, LocalScorerWeights, ScorerMode,
};

pub const STATE_CONTEXT: &str = "A coding assistant conversation is being compacted to free context. `history` is the whole conversation so far, oldest first; tool outputs are replaced by a short `result` note and long texts may be abridged. Each question asks whether one tool call, or the full output of that call, still needs to stay in the history verbatim. Whatever is not kept is deleted permanently, but the assistant can always re-run a tool or re-read a file.";

const INPUT_CHARS: [usize; 3] = [1000, 200, 60];
const TEXT_HEAD: usize = 400;
const TEXT_TAIL: usize = 150;
const REQUEST_OVERHEAD_TOKENS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolUse {
    pub tool_use_id: String,
    pub tool: String,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    #[serde(default)]
    pub tool_uses: Vec<ToolUse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_results: Vec<ToolResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub tool_use_id: String,
    pub tool: String,
    pub input: Value,
    pub call_index: usize,
    pub result_chars: usize,
    pub is_error: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallAction {
    Keep,
    DropResult,
    DropCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallReason {
    Pinned,
    Kept,
    ResultDropped,
    CallDropped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallDecision {
    pub id: String,
    pub tool_use_id: String,
    pub tool: String,
    pub keep_call: f64,
    pub keep_result: f64,
    pub action: CallAction,
    pub reason: CallReason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactOptions {
    pub goal: String,
    pub keep_threshold: f64,
    pub preserve_recent_messages: usize,
    pub max_state_tokens: usize,
    pub max_request_tokens: usize,
    pub truncate_head_chars: usize,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self {
            goal: String::new(),
            keep_threshold: 0.5,
            preserve_recent_messages: 6,
            max_state_tokens: 25_000,
            max_request_tokens: 30_000,
            truncate_head_chars: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactStats {
    pub messages_before: usize,
    pub messages_after: usize,
    pub chars_before: usize,
    pub chars_after: usize,
    pub calls: usize,
    pub kept: usize,
    pub results_dropped: usize,
    pub calls_dropped: usize,
    pub pinned: usize,
    pub state_tokens: usize,
    pub state_stage: String,
    pub requests: usize,
    #[serde(default)]
    pub local_resolved: usize,
    #[serde(default)]
    pub jev_resolved: usize,
    pub ms: u64,
}

impl CompactStats {
    pub fn reduction_ratio(&self) -> f64 {
        if self.chars_before == 0 {
            0.0
        } else {
            (self.chars_before.saturating_sub(self.chars_after)) as f64 / self.chars_before as f64
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactResult {
    pub messages: Vec<Message>,
    pub decisions: Vec<CallDecision>,
    pub stats: CompactStats,
}

#[derive(Debug, Clone, Serialize)]
struct HistoryToolCall {
    id: String,
    tool: String,
    input: String,
    result: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
enum HistoryToolCalls {
    Structured(Vec<HistoryToolCall>),
    Compact(Vec<String>),
}

#[derive(Debug, Clone, Serialize)]
struct HistoryEntry {
    i: usize,
    role: Role,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<HistoryToolCalls>,
}

#[derive(Debug, Clone, Serialize)]
struct CompactionState {
    context: &'static str,
    goal: String,
    history: Vec<HistoryEntry>,
}

struct FittedState {
    state: Value,
    tokens: usize,
    stage: String,
}

/// Fast zero-regex byte scanner implementing the exact calibrated token estimator
/// from fast-jev-compaction:
/// - ASCII word: `1 + (len - 1) / 6`
/// - ASCII digits: `len / 2.0`
/// - any other non-whitespace char: `0.9`
pub fn estimate_tokens(text: &str) -> usize {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens: f64 = 0.0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_alphabetic() {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let run = i - start;
            tokens += (1 + (run - 1) / 6) as f64;
        } else if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            tokens += (i - start) as f64 / 2.0;
        } else if b.is_ascii_whitespace() {
            i += 1;
        } else if b < 0x80 {
            tokens += 0.9;
            i += 1;
        } else {
            // Advance one UTF-8 scalar
            let ch_len = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            let ch = text[i..].chars().next().unwrap_or(' ');
            if !ch.is_whitespace() {
                tokens += 0.9;
            }
            i += ch_len;
        }
    }

    tokens.ceil() as usize
}

pub fn truncate_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    if limit == 0 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('…');
    out
}

fn abridge(text: &str, head: usize, tail: usize) -> String {
    let total = text.chars().count();
    if total <= head + tail + 40 {
        return text.to_string();
    }
    let omitted = total - head - tail;
    let head_str: String = text.chars().take(head).collect();
    let tail_str: String = text
        .chars()
        .skip(total - tail)
        .collect();
    format!("{head_str}\n[… {omitted} chars omitted …]\n{tail_str}")
}

pub fn is_pinned(index: usize, total: usize, preserve_recent: usize) -> bool {
    index == 0 || index >= total.saturating_sub(preserve_recent)
}

pub fn collect_tool_calls(messages: &[Message], preserve_recent: usize) -> Vec<ToolCall> {
    let mut results: HashMap<&str, (usize, &ToolResult)> = HashMap::new();
    for (idx, msg) in messages.iter().enumerate() {
        for r in &msg.tool_results {
            results.insert(r.tool_use_id.as_str(), (idx, r));
        }
    }
    let mut calls = Vec::new();
    for (call_idx, msg) in messages.iter().enumerate() {
        for tool in &msg.tool_uses {
            let Some(&(result_idx, res)) = results.get(tool.tool_use_id.as_str()) else {
                continue;
            };
            calls.push(ToolCall {
                id: format!("t{}", calls.len() + 1),
                tool_use_id: tool.tool_use_id.clone(),
                tool: tool.tool.clone(),
                input: tool.input.clone(),
                call_index: call_idx,
                result_chars: res.text.chars().count(),
                is_error: res.is_error,
                pinned: is_pinned(call_idx, messages.len(), preserve_recent)
                    || is_pinned(result_idx, messages.len(), preserve_recent),
            });
        }
    }
    calls
}

fn input_text(input: &Value, limit: usize) -> String {
    let json = serde_json::to_string(input).unwrap_or_else(|_| "[unserializable input]".to_string());
    truncate_chars(&json, limit)
}

fn result_note(call: &ToolCall) -> String {
    format!(
        "{}, {} chars (omitted)",
        if call.is_error { "error" } else { "ok" },
        call.result_chars
    )
}

fn compact_call_line(call: &ToolCall) -> String {
    let input = match &call.input {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let text = match v {
                    Value::String(s) => s.clone(),
                    other => truncate_chars(
                        &serde_json::to_string(other).unwrap_or_default(),
                        200,
                    ),
                };
                let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("{k}={collapsed}")
            })
            .collect::<Vec<_>>()
            .join(" "),
        other => input_text(other, 200),
    };
    format!(
        "{} {} {} → {} {}ch",
        call.id,
        call.tool,
        truncate_chars(&input, INPUT_CHARS[2]),
        if call.is_error { "error" } else { "ok" },
        call.result_chars
    )
}

fn is_trivial_ack(text: &str) -> bool {
    let t = text.trim();
    if t.len() >= 25 {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "yes"
            | "ye"
            | "yep"
            | "yeah"
            | "ok"
            | "okay"
            | "sure"
            | "do it"
            | "go"
            | "go ahead"
            | "proceed"
            | "continue"
            | "wdyt"
            | "wdyt?"
            | "thanks"
            | "thx"
            | "done"
            | "key is in"
            | "i restarted it"
    ) || t.split_whitespace().count() <= 2
}

/// First substantive user prompt (overall session goal) + last 3 substantive user prompts,
/// skipping short acknowledgements like "yes" / "do it" that would starve Jev of task context.
pub fn goal_from_messages(messages: &[Message]) -> String {
    let all_prompts: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == Role::User && !m.text.trim().is_empty() && m.tool_results.is_empty())
        .map(|m| m.text.as_str())
        .collect();
    if all_prompts.is_empty() {
        return String::new();
    }

    let substantive: Vec<&str> = all_prompts
        .iter()
        .copied()
        .filter(|t| !is_trivial_ack(t))
        .collect();
    let pool = if substantive.is_empty() {
        &all_prompts
    } else {
        &substantive
    };

    let mut picked: Vec<&str> = Vec::with_capacity(4);
    picked.push(pool[0]);
    let tail_start = pool.len().saturating_sub(3);
    for &p in &pool[tail_start..] {
        if !picked.iter().any(|&x| std::ptr::eq(x, p)) {
            picked.push(p);
        }
    }

    picked
        .into_iter()
        .map(|t| truncate_chars(t, 500))
        .collect::<Vec<_>>()
        .join("\n")
}

fn entry_tokens(entry: &HistoryEntry) -> usize {
    let s = serde_json::to_string(entry).unwrap_or_default();
    estimate_tokens(&s) + 1
}

fn calls_by_message(calls: &[ToolCall]) -> HashMap<usize, Vec<&ToolCall>> {
    let mut map: HashMap<usize, Vec<&ToolCall>> = HashMap::new();
    for call in calls {
        map.entry(call.call_index).or_default().push(call);
    }
    map
}

fn build_history_entries(
    messages: &[Message],
    calls: &[ToolCall],
    input_chars: usize,
) -> Vec<HistoryEntry> {
    let by_msg = calls_by_message(calls);
    let mut entries = Vec::with_capacity(messages.len());
    for (i, msg) in messages.iter().enumerate() {
        let tool_calls: Vec<HistoryToolCall> = by_msg
            .get(&i)
            .map(|list| {
                list.iter()
                    .map(|c| HistoryToolCall {
                        id: c.id.clone(),
                        tool: c.tool.clone(),
                        input: input_text(&c.input, input_chars),
                        result: result_note(c),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if msg.text.trim().is_empty() && tool_calls.is_empty() {
            continue;
        }
        entries.push(HistoryEntry {
            i,
            role: msg.role,
            text: msg.text.clone(),
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(HistoryToolCalls::Structured(tool_calls))
            },
        });
    }
    entries
}

fn merge_call_runs(
    history: Vec<HistoryEntry>,
    total_messages: usize,
    preserve_recent: usize,
) -> Vec<HistoryEntry> {
    let is_foldable = |e: &HistoryEntry| -> bool {
        !is_pinned(e.i, total_messages, preserve_recent)
            && e.text.is_empty()
            && matches!(e.tool_calls, Some(HistoryToolCalls::Compact(_)))
    };

    let mut merged: Vec<HistoryEntry> = Vec::with_capacity(history.len());
    for mut entry in history {
        if let Some(prev) = merged.last_mut() {
            if is_foldable(prev) && is_foldable(&entry) && prev.role == entry.role {
                if let (
                    Some(HistoryToolCalls::Compact(prev_list)),
                    Some(HistoryToolCalls::Compact(cur_list)),
                ) = (&mut prev.tool_calls, &mut entry.tool_calls)
                {
                    prev_list.append(cur_list);
                    continue;
                }
            }
        }
        merged.push(entry);
    }
    merged
}

fn fit_state(
    messages: &[Message],
    calls: &[ToolCall],
    options: &CompactOptions,
) -> Result<FittedState, String> {
    let goal = if options.goal.is_empty() {
        goal_from_messages(messages)
    } else {
        options.goal.clone()
    };

    let make_state = |history: Vec<HistoryEntry>| -> Value {
        serde_json::to_value(CompactionState {
            context: STATE_CONTEXT,
            goal: goal.clone(),
            history,
        })
        .unwrap_or(Value::Null)
    };

    let empty_state = make_state(Vec::new());
    let base_tokens = estimate_tokens(&serde_json::to_string(&empty_state).unwrap_or_default());

    let rebuild = |limit: usize| -> (Vec<HistoryEntry>, Vec<usize>, usize) {
        let hist = build_history_entries(messages, calls, limit);
        let per: Vec<usize> = hist.iter().map(entry_tokens).collect();
        let total = base_tokens + per.iter().sum::<usize>();
        (hist, per, total)
    };

    let (mut history, mut per_entry, mut tokens) = rebuild(INPUT_CHARS[0]);
    if tokens <= options.max_state_tokens {
        return Ok(FittedState {
            state: make_state(history),
            tokens,
            stage: "full".to_string(),
        });
    }

    for &limit in &INPUT_CHARS[1..] {
        let r = rebuild(limit);
        history = r.0;
        per_entry = r.1;
        tokens = r.2;
        if tokens <= options.max_state_tokens {
            return Ok(FittedState {
                state: make_state(history),
                tokens,
                stage: format!("inputs<={limit}"),
            });
        }
    }

    let total_msgs = messages.len();
    let mut order: Vec<usize> = (0..history.len())
        .filter(|&idx| !is_pinned(history[idx].i, total_msgs, options.preserve_recent_messages))
        .collect();
    order.extend(
        (0..history.len())
            .filter(|&idx| is_pinned(history[idx].i, total_msgs, options.preserve_recent_messages)),
    );

    // Stage: abridge long texts
    for &idx in &order {
        if history[idx].text.chars().count() <= TEXT_HEAD + TEXT_TAIL + 40 {
            continue;
        }
        history[idx].text = abridge(&history[idx].text, TEXT_HEAD, TEXT_TAIL);
        let now = entry_tokens(&history[idx]);
        tokens = tokens + now - per_entry[idx];
        per_entry[idx] = now;
        if tokens <= options.max_state_tokens {
            return Ok(FittedState {
                state: make_state(history),
                tokens,
                stage: "texts abridged".to_string(),
            });
        }
    }

    // Stage: collapse old non-pinned texts
    for &idx in &order {
        let pinned = is_pinned(history[idx].i, total_msgs, options.preserve_recent_messages);
        if pinned || history[idx].text.is_empty() {
            continue;
        }
        let orig_len = messages
            .get(history[idx].i)
            .map(|m| m.text.chars().count())
            .unwrap_or_else(|| history[idx].text.chars().count());
        history[idx].text = format!("[… {orig_len} chars omitted …]");
        let now = entry_tokens(&history[idx]);
        tokens = tokens + now - per_entry[idx];
        per_entry[idx] = now;
        if tokens <= options.max_state_tokens {
            return Ok(FittedState {
                state: make_state(history),
                tokens,
                stage: "old messages collapsed".to_string(),
            });
        }
    }

    // Stage: compact old tool calls to single lines
    let by_msg = calls_by_message(calls);
    for &idx in &order {
        let pinned = is_pinned(history[idx].i, total_msgs, options.preserve_recent_messages);
        let Some(own) = by_msg.get(&history[idx].i) else {
            continue;
        };
        if pinned {
            continue;
        }
        history[idx].tool_calls = Some(HistoryToolCalls::Compact(
            own.iter().map(|c| compact_call_line(c)).collect(),
        ));
        let now = entry_tokens(&history[idx]);
        tokens = tokens + now - per_entry[idx];
        per_entry[idx] = now;
        if tokens <= options.max_state_tokens {
            return Ok(FittedState {
                state: make_state(history),
                tokens,
                stage: "old calls compacted".to_string(),
            });
        }
    }

    // Stage: leave out old call-less messages
    let mut left: HashSet<usize> = HashSet::new();
    for &idx in &order {
        let pinned = is_pinned(history[idx].i, total_msgs, options.preserve_recent_messages);
        if pinned || history[idx].tool_calls.is_some() {
            continue;
        }
        left.insert(idx);
        tokens = tokens.saturating_sub(per_entry[idx]);
        if tokens <= options.max_state_tokens {
            let kept_hist: Vec<HistoryEntry> = history
                .into_iter()
                .enumerate()
                .filter(|(i, _)| !left.contains(i))
                .map(|(_, e)| e)
                .collect();
            return Ok(FittedState {
                state: make_state(kept_hist),
                tokens,
                stage: "old messages left out".to_string(),
            });
        }
    }

    // Stage: merge runs of old call-only entries
    let remaining: Vec<HistoryEntry> = history
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !left.contains(i))
        .map(|(_, e)| e)
        .collect();
    let merged = merge_call_runs(remaining, total_msgs, options.preserve_recent_messages);
    let merged_tokens = base_tokens + merged.iter().map(entry_tokens).sum::<usize>();
    if merged_tokens <= options.max_state_tokens {
        return Ok(FittedState {
            state: make_state(merged),
            tokens: merged_tokens,
            stage: "old calls merged".to_string(),
        });
    }

    Err(format!(
        "history too large for Jev (~{merged_tokens} tokens after truncation, limit {})",
        options.max_state_tokens
    ))
}

pub fn questions_for(call: &ToolCall) -> JevQuestions {
    let mut q = BTreeMap::new();
    q.insert(
        format!("call_{}", call.id),
        NoulQuestion::new(format!(
            "Tool call {} ({}) should stay in the history: knowing this call was made, with its input, still matters for what the assistant does next",
            call.id, call.tool
        )),
    );
    q.insert(
        format!("result_{}", call.id),
        NoulQuestion::new(format!(
            "The full output of tool call {} ({}, {} chars) should stay in the history verbatim: the assistant still needs its contents and re-running the tool would not do",
            call.id, call.tool, call.result_chars
        )),
    );
    q
}

pub fn batch_calls<'a>(
    calls: &'a [ToolCall],
    state_tokens: usize,
    max_request_tokens: usize,
) -> Result<Vec<Vec<&'a ToolCall>>, String> {
    let budget = max_request_tokens.saturating_sub(state_tokens + REQUEST_OVERHEAD_TOKENS);
    let mut batches: Vec<Vec<&'a ToolCall>> = Vec::new();
    let mut current: Vec<&'a ToolCall> = Vec::new();
    let mut current_tokens = 0usize;

    for call in calls {
        let q = questions_for(call);
        let q_tokens = estimate_tokens(&serde_json::to_string(&q).unwrap_or_default());
        if !current.is_empty() && current_tokens + q_tokens > budget {
            batches.push(current);
            current = Vec::new();
            current_tokens = 0;
        }
        if current.is_empty() && q_tokens > budget {
            return Err(format!(
                "state leaves no room for questions (~{state_tokens} of {max_request_tokens} tokens)"
            ));
        }
        current.push(call);
        current_tokens += q_tokens;
    }
    if !current.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

fn decide_call(call: &ToolCall, keep_call: f64, keep_result: f64, threshold: f64) -> CallDecision {
    if call.pinned {
        return CallDecision {
            id: call.id.clone(),
            tool_use_id: call.tool_use_id.clone(),
            tool: call.tool.clone(),
            keep_call,
            keep_result,
            action: CallAction::Keep,
            reason: CallReason::Pinned,
        };
    }
    if keep_result >= threshold {
        return CallDecision {
            id: call.id.clone(),
            tool_use_id: call.tool_use_id.clone(),
            tool: call.tool.clone(),
            keep_call,
            keep_result,
            action: CallAction::Keep,
            reason: CallReason::Kept,
        };
    }
    if keep_call >= threshold {
        return CallDecision {
            id: call.id.clone(),
            tool_use_id: call.tool_use_id.clone(),
            tool: call.tool.clone(),
            keep_call,
            keep_result,
            action: CallAction::DropResult,
            reason: CallReason::ResultDropped,
        };
    }
    CallDecision {
        id: call.id.clone(),
        tool_use_id: call.tool_use_id.clone(),
        tool: call.tool.clone(),
        keep_call,
        keep_result,
        action: CallAction::DropCall,
        reason: CallReason::CallDropped,
    }
}

fn truncated_result_text(text: &str, is_error: bool, head_chars: usize) -> String {
    let total = text.chars().count();
    if total <= head_chars + 120 {
        return text.to_string();
    }
    let head = if head_chars > 0 {
        let slice: String = text.chars().take(head_chars).collect();
        format!("{slice}\n")
    } else {
        String::new()
    };
    format!(
        "{head}[tokencrunch truncated {} chars of this tool result{}; re-run the tool if needed]",
        total - head_chars,
        if is_error { " (error)" } else { "" }
    )
}

fn apply_decisions(
    messages: &[Message],
    decisions: &[CallDecision],
    head_chars: usize,
) -> Vec<Message> {
    let mut actions: HashMap<&str, CallAction> = HashMap::new();
    for d in decisions {
        if d.action != CallAction::Keep {
            actions.insert(d.tool_use_id.as_str(), d.action);
        }
    }

    let mut kept = Vec::with_capacity(messages.len());
    for msg in messages {
        let touched = msg
            .tool_uses
            .iter()
            .any(|t| actions.contains_key(t.tool_use_id.as_str()))
            || msg
                .tool_results
                .iter()
                .any(|r| actions.contains_key(r.tool_use_id.as_str()));
        if !touched {
            kept.push(msg.clone());
            continue;
        }

        let tool_uses: Vec<ToolUse> = msg
            .tool_uses
            .iter()
            .filter(|t| actions.get(t.tool_use_id.as_str()) != Some(&CallAction::DropCall))
            .map(|t| {
                if actions.get(t.tool_use_id.as_str()) != Some(&CallAction::DropResult) {
                    return t.clone();
                }
                let mut copy = t.clone();
                if let Some(ref txt) = t.text {
                    copy.text = Some(truncated_result_text(txt, t.is_error, head_chars));
                }
                copy
            })
            .collect();

        let tool_results: Vec<ToolResult> = msg
            .tool_results
            .iter()
            .filter(|r| actions.get(r.tool_use_id.as_str()) != Some(&CallAction::DropCall))
            .map(|r| {
                if actions.get(r.tool_use_id.as_str()) != Some(&CallAction::DropResult) {
                    return r.clone();
                }
                ToolResult {
                    tool_use_id: r.tool_use_id.clone(),
                    text: truncated_result_text(&r.text, r.is_error, head_chars),
                    is_error: r.is_error,
                }
            })
            .collect();

        if msg.text.trim().is_empty() && tool_uses.is_empty() && tool_results.is_empty() {
            continue;
        }
        kept.push(Message {
            role: msg.role,
            text: msg.text.clone(),
            tool_uses,
            tool_results,
            step_index: msg.step_index,
        });
    }
    kept
}

pub fn message_chars(msg: &Message) -> usize {
    let mut total = msg.text.chars().count();
    for t in &msg.tool_uses {
        total += serde_json::to_string(&t.input)
            .map(|s| s.chars().count())
            .unwrap_or(20);
    }
    for r in &msg.tool_results {
        total += r.text.chars().count();
    }
    total
}

/// Exact fast-jev-compaction algorithm (pure Jev mode; preserved for compatibility).
#[allow(dead_code)]
pub fn compact(
    messages: &[Message],
    asker: &dyn JevAsker,
    options: &CompactOptions,
) -> Result<CompactResult, String> {
    compact_with_mode(messages, Some(asker), options, ScorerMode::Jev)
}

/// Compacts a transcript using:
/// - `ScorerMode::Local` (or `asker == None`): tiny 128-byte in-binary Rust model (<0.1ms, offline)
/// - `ScorerMode::Hybrid`: confident keeps/drops resolved locally, ambiguous middle (`0.25..0.75`) sent to Jev
/// - `ScorerMode::Jev`: all candidate calls sent to Jev concurrently
/// Whenever Jev scores calls, logs numeric-only feature+label samples for `tokencrunch train`.
pub fn compact_with_mode(
    messages: &[Message],
    asker: Option<&dyn JevAsker>,
    options: &CompactOptions,
    mode: ScorerMode,
) -> Result<CompactResult, String> {
    let started = Instant::now();
    let calls = collect_tool_calls(messages, options.preserve_recent_messages);
    let candidates: Vec<ToolCall> = calls.iter().filter(|c| !c.pinned).cloned().collect();
    let chars_before: usize = messages.iter().map(message_chars).sum();

    let mut state_tokens = 0usize;
    let mut state_stage = String::new();
    let mut request_count = 0usize;
    let mut local_resolved = 0usize;
    let mut jev_resolved = 0usize;
    let mut answers: HashMap<String, (f64, f64)> = HashMap::new();

    if !candidates.is_empty() {
        let effective_mode = if asker.is_none() {
            ScorerMode::Local
        } else {
            mode
        };
        let features = extract_all_features(messages, &calls, &options.goal);
        let weights = LocalScorerWeights::load();

        // If Ettin-17M INT8 ONNX is installed and we're in Local or Hybrid mode,
        // compute true semantic cross-encoder scores for all unpinned calls in one batch.
        let ettin_scores: Option<HashMap<String, f64>> =
            if matches!(effective_mode, ScorerMode::Local | ScorerMode::Hybrid)
                && crate::rerank::is_available()
            {
                let goal = if options.goal.is_empty() {
                    goal_from_messages(messages)
                } else {
                    options.goal.clone()
                };
                let docs: Vec<String> = candidates
                    .iter()
                    .map(|c| {
                        let inp = serde_json::to_string(&c.input).unwrap_or_default();
                        let preview: String = inp.chars().take(240).collect();
                        format!("{} {}", c.tool, preview)
                    })
                    .collect();
                crate::rerank::score_docs_if_available(&goal, &docs).map(|probs| {
                    candidates
                        .iter()
                        .zip(probs)
                        .map(|(c, p)| (c.id.clone(), p))
                        .collect()
                })
            } else {
                None
            };

        let local_predict = |c: &ToolCall| -> Option<(f64, f64)> {
            let x = features.get(&c.id)?;
            let base = weights.predict(x);
            if let Some(ref emap) = ettin_scores {
                if let Some(&p_sem) = emap.get(&c.id) {
                    return Some(crate::rerank::fuse_semantic_and_structural(p_sem, x, base));
                }
            }
            Some(base)
        };

        let jev_candidates: Vec<ToolCall> = match effective_mode {
            ScorerMode::Local => {
                state_stage = if ettin_scores.is_some() {
                    "ettin-17m-local".to_string()
                } else {
                    "local-model".to_string()
                };
                for c in &candidates {
                    if let Some(pred) = local_predict(c) {
                        answers.insert(c.id.clone(), pred);
                        local_resolved += 1;
                    }
                }
                Vec::new()
            }
            ScorerMode::Hybrid => {
                let mut uncertain = Vec::new();
                for c in &candidates {
                    if let Some((pc, pr)) = local_predict(c) {
                        let confident_drop = pc < 0.25 && pr < 0.25;
                        let confident_keep = pr > 0.75;
                        let confident_trunc = pc > 0.75 && pr < 0.25;
                        if confident_drop || confident_keep || confident_trunc {
                            answers.insert(c.id.clone(), (pc, pr));
                            local_resolved += 1;
                        } else {
                            uncertain.push(c.clone());
                        }
                    } else {
                        uncertain.push(c.clone());
                    }
                }
                if uncertain.is_empty() {
                    state_stage = if ettin_scores.is_some() {
                        "ettin-17m-confident".to_string()
                    } else {
                        "local-confident".to_string()
                    };
                }
                uncertain
            }
            ScorerMode::Jev => candidates.clone(),
        };

        if let (Some(asker_ref), false) = (asker, jev_candidates.is_empty()) {
            let fitted = fit_state(messages, &calls, options)?;
            state_tokens = fitted.tokens;
            state_stage = fitted.stage;
            let batches = batch_calls(&jev_candidates, state_tokens, options.max_request_tokens)?;
            request_count = batches.len();

            let state_ref = &fitted.state;
            let batch_results: Vec<Result<Vec<(String, (f64, f64))>, String>> =
                std::thread::scope(|s| {
                    let handles: Vec<_> = batches
                        .iter()
                        .map(|batch| {
                            s.spawn(move || {
                                let mut qs: JevQuestions = BTreeMap::new();
                                for call in batch {
                                    qs.extend(questions_for(call));
                                }
                                let resp = asker_ref.ask(state_ref, &qs)?;
                                let mut out = Vec::with_capacity(batch.len());
                                for call in batch {
                                    let kc =
                                        noul_answer(&resp.answers, &format!("call_{}", call.id))?;
                                    let kr = noul_answer(
                                        &resp.answers,
                                        &format!("result_{}", call.id),
                                    )?;
                                    out.push((call.id.clone(), (kc, kr)));
                                }
                                Ok(out)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join()
                                .map_err(|_| "Jev worker thread panicked".to_string())?
                        })
                        .collect()
                });

            let mut distill_rows: Vec<DistillSample> = Vec::with_capacity(jev_candidates.len());
            for res in batch_results {
                for (id, pair) in res? {
                    if let Some(x) = features.get(&id) {
                        distill_rows.push(DistillSample {
                            x: *x,
                            y_call: pair.0 as f32,
                            y_result: pair.1 as f32,
                        });
                    }
                    answers.insert(id, pair);
                    jev_resolved += 1;
                }
            }
            record_distill_samples(&distill_rows);
        }
    }

    let decisions: Vec<CallDecision> = calls
        .iter()
        .map(|call| {
            let (kc, kr) = answers.get(&call.id).copied().unwrap_or((1.0, 1.0));
            decide_call(call, kc, kr, options.keep_threshold)
        })
        .collect();

    let kept_messages = apply_decisions(messages, &decisions, options.truncate_head_chars);
    let chars_after: usize = kept_messages.iter().map(message_chars).sum();

    let count_reason = |r: CallReason| decisions.iter().filter(|d| d.reason == r).count();

    Ok(CompactResult {
        stats: CompactStats {
            messages_before: messages.len(),
            messages_after: kept_messages.len(),
            chars_before,
            chars_after,
            calls: calls.len(),
            kept: count_reason(CallReason::Kept),
            results_dropped: count_reason(CallReason::ResultDropped),
            calls_dropped: count_reason(CallReason::CallDropped),
            pinned: count_reason(CallReason::Pinned),
            state_tokens,
            state_stage,
            requests: request_count,
            local_resolved,
            jev_resolved,
            ms: started.elapsed().as_millis() as u64,
        },
        messages: kept_messages,
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jev::{JevAnswer, JevResponse};

    struct FakeJev {
        scores: HashMap<String, f64>,
    }

    impl JevAsker for FakeJev {
        fn ask(&self, _state: &Value, questions: &JevQuestions) -> Result<JevResponse, String> {
            let mut answers = BTreeMap::new();
            for k in questions.keys() {
                let v = self.scores.get(k).copied().unwrap_or(0.1);
                answers.insert(k.clone(), JevAnswer { noul: Some(v) });
            }
            Ok(JevResponse {
                model: Some("fake".to_string()),
                answers,
                usage: None,
            })
        }
    }

    fn make_tool_pair(id: &str, tool: &str, out_len: usize) -> (Message, Message) {
        (
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![ToolUse {
                    tool_use_id: id.to_string(),
                    tool: tool.to_string(),
                    input: serde_json::json!({"Path": format!("src/{id}.rs")}),
                    text: None,
                    is_error: false,
                }],
                tool_results: vec![],
                step_index: None,
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![ToolResult {
                    tool_use_id: id.to_string(),
                    text: "x".repeat(out_len),
                    is_error: false,
                }],
                step_index: None,
            },
        )
    }

    #[test]
    fn estimate_tokens_matches_calibration() {
        assert_eq!(estimate_tokens("hello"), 1);
        assert_eq!(estimate_tokens("abcdefg"), 2);
        assert_eq!(estimate_tokens("1234"), 2);
        assert!(estimate_tokens(r#"{"a":1,"b":"hello"}"#) >= 10);
    }

    #[test]
    fn goal_skips_short_acks_and_pins_initial_prompt() {
        let msgs = vec![
            Message {
                role: Role::User,
                text: "Build a Rust context compaction plugin for Antigravity".into(),
                tool_uses: vec![],
                tool_results: vec![],
                step_index: Some(0),
            },
            Message {
                role: Role::User,
                text: "Add BM25 log search and retry-loop guard".into(),
                tool_uses: vec![],
                tool_results: vec![],
                step_index: Some(5),
            },
            Message {
                role: Role::User,
                text: "yes".into(),
                tool_uses: vec![],
                tool_results: vec![],
                step_index: Some(10),
            },
            Message {
                role: Role::User,
                text: "key is in".into(),
                tool_uses: vec![],
                tool_results: vec![],
                step_index: Some(12),
            },
        ];
        let g = goal_from_messages(&msgs);
        assert!(g.contains("Rust context compaction plugin"));
        assert!(g.contains("BM25 log search"));
        assert!(!g.contains("key is in"));
    }

    #[test]
    fn compacts_keep_truncate_drop_and_pins() {
        let mut msgs = vec![Message {
            role: Role::User,
            text: "Fix bug".to_string(),
            tool_uses: vec![],
            tool_results: vec![],
            step_index: Some(0),
        }];
        let (a1, r1) = make_tool_pair("u1", "read_file", 2000);
        let (a2, r2) = make_tool_pair("u2", "run_command", 2000);
        let (a3, r3) = make_tool_pair("u3", "read_file", 2000);
        let (a4, r4) = make_tool_pair("u4", "read_file", 2000);
        msgs.extend([a1, r1, a2, r2, a3, r3, a4, r4]);

        let mut scores = HashMap::new();
        // t1: keep verbatim
        scores.insert("call_t1".into(), 0.9);
        scores.insert("result_t1".into(), 0.8);
        // t2: keep call, drop result
        scores.insert("call_t2".into(), 0.7);
        scores.insert("result_t2".into(), 0.2);
        // t3: drop both
        scores.insert("call_t3".into(), 0.1);
        scores.insert("result_t3".into(), 0.1);
        // t4 is pinned (preserve_recent_messages = 2)

        let fake = FakeJev { scores };
        let opts = CompactOptions {
            preserve_recent_messages: 2,
            ..Default::default()
        };
        let res = compact(&msgs, &fake, &opts).unwrap();
        assert_eq!(res.stats.kept, 1);
        assert_eq!(res.stats.results_dropped, 1);
        assert_eq!(res.stats.calls_dropped, 1);
        assert_eq!(res.stats.pinned, 1);
        assert!(res.stats.reduction_ratio() > 0.35);
    }

    #[test]
    fn prunes_stale_pi_tool_results_preserving_tool_call_ids() {
        let mut raw_msgs = vec![
            json!({"role": "user", "content": "Fix NaN crash in src/solver.rs"}),
            json!({
                "role": "assistant",
                "content": [{"type": "toolCall", "id": "tc1", "name": "read", "arguments": {"path": "src/old.rs"}}]
            }),
            json!({
                "role": "toolResult",
                "toolCallId": "tc1",
                "toolName": "read",
                "isError": false,
                "content": [{"type": "text", "text": "x".repeat(4000)}]
            }),
            json!({
                "role": "assistant",
                "content": [{
                    "type": "toolCall",
                    "id": "tc_edit",
                    "name": "edit",
                    "arguments": {"path": "src/old.rs", "oldText": "line\n".repeat(120), "newText": "new\n".repeat(140)}
                }]
            }),
            json!({
                "role": "toolResult",
                "toolCallId": "tc_edit",
                "toolName": "edit",
                "isError": false,
                "content": [{"type": "text", "text": "ok"}]
            }),
            // 4 PNG vision results -> oldest 1 should be aged out, latest 3 kept
            json!({"role": "toolResult", "toolCallId": "img1", "toolName": "read", "content": [{"type": "image", "data": "AAAA"}]}),
            json!({"role": "toolResult", "toolCallId": "img2", "toolName": "read", "content": [{"type": "image", "data": "BBBB"}]}),
            json!({"role": "toolResult", "toolCallId": "img3", "toolName": "read", "content": [{"type": "image", "data": "CCCC"}]}),
            json!({"role": "toolResult", "toolCallId": "img4", "toolName": "read", "content": [{"type": "image", "data": "DDDD"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "ok"}]}),
            json!({"role": "user", "content": "check solver"}),
        ];
        let res = prune_pi_context(&mut raw_msgs, None, ScorerMode::Local, 2, 250).unwrap();
        assert!(res.pruned_results >= 1, "superseded read should be pruned");
        assert_eq!(res.collapsed_edits, 1, "old succeeded edit args should collapse");
        assert_eq!(res.pruned_images, 1, "4th oldest PNG should be aged out");
        assert!(res.chars_after < res.chars_before);
        // toolCallId pairing must remain intact
        assert_eq!(raw_msgs[2]["toolCallId"], "tc1");
        assert!(raw_msgs[2]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("tokencrunch"));
        assert!(raw_msgs[3]["content"][0]["arguments"]["summary"]
            .as_str()
            .unwrap()
            .contains("applied edit to src/old.rs"));
        assert_eq!(raw_msgs[5]["content"][0]["type"], "text");
        assert_eq!(raw_msgs[6]["content"][0]["type"], "image");
        assert_eq!(raw_msgs[8]["content"][0]["type"], "image");
    }
}

#[derive(Debug, Serialize)]
pub struct PruneContextResult {
    pub pruned: bool,
    pub pruned_results: usize,
    pub collapsed_edits: usize,
    pub pruned_images: usize,
    pub chars_before: usize,
    pub chars_after: usize,
    pub elapsed_ms: u64,
}

/// Live context pruner for harnesses that expose a mutable `context` hook (e.g. Pi `pi.dev`).
/// Converts raw Pi `AgentMessage` JSON array into internal `Message`s, scores older tool calls
/// with Ettin-17M / 128B / Jev, and replaces only bulky dropped `toolResult` bodies in-place
/// with a 1-line stub — preserving every `toolCallId` pair for strict Anthropic/OpenAI/Gemini APIs.
pub fn prune_pi_context(
    raw_messages: &mut [Value],
    asker: Option<&dyn JevAsker>,
    mode: ScorerMode,
    keep_recent_messages: usize,
    min_result_chars: usize,
) -> Result<PruneContextResult, String> {
    let t0 = Instant::now();
    let chars_before: usize = raw_messages
        .iter()
        .map(|v| serde_json::to_string(v).map(|s| s.len()).unwrap_or(0))
        .sum();

    let mut internal: Vec<Message> = Vec::with_capacity(raw_messages.len());
    for (idx, v) in raw_messages.iter().enumerate() {
        let role_str = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
        match role_str {
            "user" => {
                let text = extract_pi_text(v.get("content"));
                internal.push(Message {
                    role: Role::User,
                    text,
                    tool_uses: vec![],
                    tool_results: vec![],
                    step_index: Some(idx),
                });
            }
            "assistant" => {
                let mut text_parts = Vec::new();
                let mut tool_uses = Vec::new();
                if let Some(arr) = v.get("content").and_then(|c| c.as_array()) {
                    for b in arr {
                        let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        if bt == "text" {
                            if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                text_parts.push(t.to_string());
                            }
                        } else if bt == "toolCall" || bt == "tool_use" {
                            let id = b
                                .get("id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            let tool = b
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let input = b
                                .get("arguments")
                                .or_else(|| b.get("input"))
                                .cloned()
                                .unwrap_or(Value::Object(Default::default()));
                            tool_uses.push(ToolUse {
                                tool_use_id: id,
                                tool,
                                input,
                                text: None,
                                is_error: false,
                            });
                        }
                    }
                } else {
                    let t = extract_pi_text(v.get("content"));
                    if !t.is_empty() {
                        text_parts.push(t);
                    }
                }
                internal.push(Message {
                    role: Role::Assistant,
                    text: text_parts.join("\n"),
                    tool_uses,
                    tool_results: vec![],
                    step_index: Some(idx),
                });
            }
            "toolResult" => {
                let tid = v
                    .get("toolCallId")
                    .or_else(|| v.get("tool_use_id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
                let text = extract_pi_text(v.get("content"));
                internal.push(Message {
                    role: Role::User,
                    text: String::new(),
                    tool_uses: vec![],
                    tool_results: vec![ToolResult {
                        tool_use_id: tid,
                        text,
                        is_error: is_err,
                    }],
                    step_index: Some(idx),
                });
            }
            _ => {}
        }
    }

    let opts = CompactOptions {
        preserve_recent_messages: keep_recent_messages,
        ..Default::default()
    };
    let comp = compact_with_mode(&internal, asker, &opts, mode)?;

    let mut drop_ids: HashMap<String, String> = HashMap::new();
    for d in &comp.decisions {
        if matches!(d.action, CallAction::DropCall | CallAction::DropResult) {
            drop_ids.insert(d.tool_use_id.clone(), d.tool.clone());
        }
    }

    // Track latest message touching each file path (for instant superseded-read collapse)
    // and whether each toolCallId succeeded (for collapsing old bulky edit/write payloads).
    let mut latest_path_msg: HashMap<String, usize> = HashMap::new();
    let mut read_path_by_id: HashMap<String, (usize, String)> = HashMap::new();
    let mut result_is_error: HashMap<String, bool> = HashMap::new();
    for (idx, v) in raw_messages.iter().enumerate() {
        let role_str = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
        if role_str == "assistant" {
            if let Some(arr) = v.get("content").and_then(|c| c.as_array()) {
                for b in arr {
                    let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    if bt != "toolCall" && bt != "tool_use" {
                        continue;
                    }
                    let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let args = b.get("arguments").or_else(|| b.get("input"));
                    if let Some(p) = args.and_then(extract_arg_path) {
                        let e = latest_path_msg.entry(p.clone()).or_insert(0);
                        *e = (*e).max(idx);
                        if matches!(name, "read" | "Read" | "read_file" | "view_file") && !id.is_empty() {
                            read_path_by_id.insert(id.to_string(), (idx, p));
                        }
                    }
                }
            }
        } else if role_str == "toolResult" {
            let tid = v
                .get("toolCallId")
                .or_else(|| v.get("tool_use_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
            if !tid.is_empty() {
                result_is_error.insert(tid.to_string(), is_err);
            }
        }
    }

    let mut pruned_results = 0usize;
    let mut collapsed_edits = 0usize;
    let mut pruned_images = 0usize;
    let keep_tail_from = raw_messages.len().saturating_sub(keep_recent_messages);

    // 1. Prune scored-out or superseded toolResult bodies + collapse old succeeded edit/write args
    for (idx, v) in raw_messages.iter_mut().enumerate() {
        if idx >= keep_tail_from {
            break;
        }
        let role_str = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
        if role_str == "toolResult" {
            let tid = v
                .get("toolCallId")
                .or_else(|| v.get("tool_use_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let superseded_path = read_path_by_id.get(&tid).and_then(|(call_idx, p)| {
                latest_path_msg
                    .get(p)
                    .filter(|&&last| last > *call_idx)
                    .map(|_| p.clone())
            });
            let dropped_tool = drop_ids.get(&tid).cloned();
            if superseded_path.is_none() && dropped_tool.is_none() {
                continue;
            }
            let cur_text = extract_pi_text(v.get("content"));
            if cur_text.len() < min_result_chars
                || cur_text.starts_with("[pruned by tokencrunch")
                || cur_text.starts_with("[superseded by")
            {
                continue;
            }
            let stub = if let Some(p) = superseded_path {
                format!(
                    "[superseded by later read/edit of {p} · {} chars pruned by tokencrunch]",
                    cur_text.len()
                )
            } else {
                let tool_name = dropped_tool.unwrap_or_else(|| "tool".to_string());
                format!(
                    "[pruned by tokencrunch · {tool_name} ({} chars) · older irrelevant output dropped]",
                    cur_text.len()
                )
            };
            if let Some(obj) = v.as_object_mut() {
                obj.insert("content".to_string(), json!([{"type": "text", "text": stub}]));
                pruned_results += 1;
            }
        } else if role_str == "assistant" {
            if let Some(arr) = v.get_mut("content").and_then(|c| c.as_array_mut()) {
                for b in arr {
                    let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    if bt != "toolCall" && bt != "tool_use" {
                        continue;
                    }
                    let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if !matches!(
                        name.as_str(),
                        "edit" | "Edit" | "edit_file" | "write" | "Write" | "write_file"
                    ) {
                        continue;
                    }
                    // Only collapse edits that succeeded (never hide a failed edit!)
                    if *result_is_error.get(&id).unwrap_or(&false) {
                        continue;
                    }
                    let arg_key = if b.get("arguments").is_some() {
                        "arguments"
                    } else {
                        "input"
                    };
                    let Some(arg_val) = b.get(arg_key) else {
                        continue;
                    };
                    let raw_len = serde_json::to_string(arg_val).map(|s| s.len()).unwrap_or(0);
                    if raw_len < 600 || arg_val.get("summary").is_some() {
                        continue;
                    }
                    let path = extract_arg_path(arg_val).unwrap_or_else(|| "<file>".to_string());
                    let summary = if matches!(name.as_str(), "edit" | "Edit" | "edit_file") {
                        let old_l = arg_val
                            .get("oldText")
                            .or_else(|| arg_val.get("Target"))
                            .or_else(|| arg_val.get("old_string"))
                            .and_then(|x| x.as_str())
                            .map(|s| s.lines().count())
                            .unwrap_or(0);
                        let new_l = arg_val
                            .get("newText")
                            .or_else(|| arg_val.get("Replacement"))
                            .or_else(|| arg_val.get("new_string"))
                            .and_then(|x| x.as_str())
                            .map(|s| s.lines().count())
                            .unwrap_or(0);
                        format!(
                            "[applied edit to {path} (-{old_l}/+{new_l} lines, {raw_len}B collapsed by tokencrunch)]"
                        )
                    } else {
                        let lines = arg_val
                            .get("content")
                            .or_else(|| arg_val.get("Content"))
                            .and_then(|x| x.as_str())
                            .map(|s| s.lines().count())
                            .unwrap_or(0);
                        format!(
                            "[wrote {path} ({lines} lines, {raw_len}B collapsed by tokencrunch)]"
                        )
                    };
                    if let Some(obj) = b.as_object_mut() {
                        obj.insert(
                            arg_key.to_string(),
                            json!({"path": path, "summary": summary}),
                        );
                        collapsed_edits += 1;
                    }
                }
            }
        }
    }

    // 2. Age out older vision image blocks across the full conversation, keeping latest 3 live
    const MAX_LIVE_IMAGES: usize = 3;
    let mut image_coords: Vec<(usize, usize)> = Vec::new();
    for (mi, v) in raw_messages.iter().enumerate() {
        if let Some(arr) = v.get("content").and_then(|c| c.as_array()) {
            for (bi, b) in arr.iter().enumerate() {
                if matches!(
                    b.get("type").and_then(|x| x.as_str()),
                    Some("image" | "image_url")
                ) {
                    image_coords.push((mi, bi));
                }
            }
        }
    }
    if image_coords.len() > MAX_LIVE_IMAGES {
        let drop_count = image_coords.len() - MAX_LIVE_IMAGES;
        for (mi, bi) in image_coords.into_iter().take(drop_count) {
            if let Some(arr) = raw_messages[mi]
                .get_mut("content")
                .and_then(|c| c.as_array_mut())
            {
                if let Some(slot) = arr.get_mut(bi) {
                    *slot = json!({
                        "type": "text",
                        "text": "[older image pruned by tokencrunch — re-read file if needed]"
                    });
                    pruned_images += 1;
                }
            }
        }
    }

    let chars_after: usize = raw_messages
        .iter()
        .map(|v| serde_json::to_string(v).map(|s| s.len()).unwrap_or(0))
        .sum();

    Ok(PruneContextResult {
        pruned: pruned_results > 0 || collapsed_edits > 0 || pruned_images > 0,
        pruned_results,
        collapsed_edits,
        pruned_images,
        chars_before,
        chars_after,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    })
}

fn extract_arg_path(v: &Value) -> Option<String> {
    for k in ["path", "Path", "file_path", "TargetFile"] {
        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn extract_pi_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for b in arr {
            if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                    parts.push(t);
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}
