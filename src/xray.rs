use serde::Serialize;
use std::collections::HashMap;

use crate::compact::{
    collect_tool_calls, compact_with_mode, estimate_tokens, CallAction, CompactOptions, Message,
};
use crate::jev::JevAsker;
use crate::scorer::{extract_all_features, LocalScorerWeights, ScorerMode, TrainReport};

#[derive(Debug, Serialize)]
pub struct ToolCallCost {
    pub rank: usize,
    pub step_index: Option<usize>,
    pub tool: String,
    pub input_preview: String,
    pub chars: usize,
    pub est_tokens: usize,
    pub pct_of_tool_bloat: f64,
    pub is_error: bool,
}

#[derive(Debug, Serialize)]
pub struct ToolCategoryCost {
    pub tool: String,
    pub calls: usize,
    pub chars: usize,
    pub est_tokens: usize,
    pub pct_of_tool_bloat: f64,
}

#[derive(Debug, Serialize)]
pub struct XrayReport {
    pub total_messages: usize,
    pub total_chars: usize,
    pub total_est_tokens: usize,
    pub tool_output_chars: usize,
    pub tool_output_est_tokens: usize,
    pub tool_bloat_pct: f64,
    pub by_tool: Vec<ToolCategoryCost>,
    pub top_calls: Vec<ToolCallCost>,
}

pub fn build_xray(messages: &[Message], top_n: usize) -> XrayReport {
    let mut results_by_id: HashMap<&str, (&str, bool)> = HashMap::new();
    for m in messages {
        for r in &m.tool_results {
            results_by_id.insert(r.tool_use_id.as_str(), (r.text.as_str(), r.is_error));
        }
    }

    let mut total_chars = 0usize;
    let mut total_est_tokens = 0usize;
    let mut tool_output_chars = 0usize;
    let mut tool_output_est_tokens = 0usize;

    let mut by_tool_map: HashMap<String, (usize, usize, usize)> = HashMap::new();
    let mut raw_calls: Vec<(Option<usize>, String, String, usize, usize, bool)> = Vec::new();

    for m in messages {
        total_chars += m.text.len();
        total_est_tokens += estimate_tokens(&m.text);

        for u in &m.tool_uses {
            let inp = serde_json::to_string(&u.input).unwrap_or_default();
            let inp_tok = estimate_tokens(&inp);
            total_chars += inp.len();
            total_est_tokens += inp_tok;

            let (res_text, is_err) = results_by_id
                .get(u.tool_use_id.as_str())
                .copied()
                .unwrap_or(("", u.is_error));
            let res_chars = res_text.len();
            let res_tok = estimate_tokens(res_text);

            total_chars += res_chars;
            total_est_tokens += res_tok;
            tool_output_chars += res_chars + inp.len();
            tool_output_est_tokens += res_tok + inp_tok;

            let entry = by_tool_map.entry(u.tool.clone()).or_insert((0, 0, 0));
            entry.0 += 1;
            entry.1 += res_chars + inp.len();
            entry.2 += res_tok + inp_tok;

            let preview = summarize_tool_input(&u.input);
            raw_calls.push((
                m.step_index,
                u.tool.clone(),
                preview,
                res_chars + inp.len(),
                res_tok + inp_tok,
                is_err,
            ));
        }
    }

    let bloat_denom = tool_output_est_tokens.max(1) as f64;
    let mut by_tool: Vec<ToolCategoryCost> = by_tool_map
        .into_iter()
        .map(|(tool, (calls, chars, est_tokens))| ToolCategoryCost {
            tool,
            calls,
            chars,
            est_tokens,
            pct_of_tool_bloat: (est_tokens as f64 * 100.0) / bloat_denom,
        })
        .collect();
    by_tool.sort_by(|a, b| b.est_tokens.cmp(&a.est_tokens));

    raw_calls.sort_by(|a, b| b.4.cmp(&a.4));
    let top_calls: Vec<ToolCallCost> = raw_calls
        .into_iter()
        .take(top_n)
        .enumerate()
        .map(
            |(i, (step_index, tool, input_preview, chars, est_tokens, is_error))| ToolCallCost {
                rank: i + 1,
                step_index,
                tool,
                input_preview,
                chars,
                est_tokens,
                pct_of_tool_bloat: (est_tokens as f64 * 100.0) / bloat_denom,
                is_error,
            },
        )
        .collect();

    let tool_bloat_pct = if total_est_tokens > 0 {
        (tool_output_est_tokens as f64 * 100.0) / (total_est_tokens as f64)
    } else {
        0.0
    };

    XrayReport {
        total_messages: messages.len(),
        total_chars,
        total_est_tokens,
        tool_output_chars,
        tool_output_est_tokens,
        tool_bloat_pct,
        by_tool,
        top_calls,
    }
}

fn summarize_tool_input(input: &serde_json::Value) -> String {
    if let Some(obj) = input.as_object() {
        for key in ["Path", "path", "file_path", "CommandLine", "command", "query", "ToolName"] {
            if let Some(v) = obj.get(key).and_then(|x| x.as_str()) {
                let single: String = v.split_whitespace().collect::<Vec<_>>().join(" ");
                let clipped: String = single.chars().take(72).collect();
                return clipped;
            }
        }
    }
    let raw = serde_json::to_string(input).unwrap_or_default();
    raw.chars().take(72).collect()
}

pub fn render_xray(report: &XrayReport) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str(&format!(
        "Context Bloat X-Ray · {} msgs · ~{} est tokens ({:.1}% is tool calls/outputs: ~{} tok)\n\n",
        report.total_messages,
        format_k(report.total_est_tokens),
        report.tool_bloat_pct,
        format_k(report.tool_output_est_tokens),
    ));

    out.push_str("By tool:\n");
    for cat in report.by_tool.iter().take(10) {
        let bar_len = ((cat.pct_of_tool_bloat / 5.0).round() as usize).clamp(1, 20);
        let bar = "█".repeat(bar_len);
        out.push_str(&format!(
            "  {:<18} {:>3}x  {:>6} tok ({:>4.1}%)  {bar}\n",
            cat.tool,
            cat.calls,
            format_k(cat.est_tokens),
            cat.pct_of_tool_bloat
        ));
    }

    out.push_str("\nHeaviest tool calls:\n");
    for c in &report.top_calls {
        let step = c
            .step_index
            .map(|s| format!("step {:<3}", s))
            .unwrap_or_else(|| "step -  ".to_string());
        let err = if c.is_error { " [ERR]" } else { "" };
        out.push_str(&format!(
            "  #{:<2} {:>6} tok ({:>4.1}%)  {}  {:<14} {}{}\n",
            c.rank,
            format_k(c.est_tokens),
            c.pct_of_tool_bloat,
            step,
            c.tool,
            c.input_preview,
            err
        ));
    }
    out
}

fn format_k(n: usize) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        format!("{n}")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RetuneMismatch {
    pub tool: String,
    pub input_preview: String,
    pub chars: usize,
    pub kind: String, // "false_drop" | "false_keep"
    pub local_call: f64,
    pub local_result: f64,
    pub jev_call: f64,
    pub jev_result: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetuneSessionAudit {
    pub label: String,
    pub format: String,
    pub scored_calls: usize,
    pub jev_kept_calls: usize,
    pub jev_dropped_calls: usize,
    pub jev_requests: usize,
    pub elapsed_ms: u64,
    pub agreement_pct: f64,
    pub false_drops: usize,
    pub false_keeps: usize,
    pub top_mismatches: Vec<RetuneMismatch>,
}

/// Runs Jev on a parsed transcript (recording numeric distillation samples automatically)
/// and audits where the current 128B local scorer disagrees with Jev.
pub fn audit_session_for_retune(
    label: &str,
    format: &str,
    messages: &[Message],
    jev: &dyn JevAsker,
    top_mismatches: usize,
) -> Result<RetuneSessionAudit, String> {
    let opts = CompactOptions::default();
    let weights = LocalScorerWeights::load();
    let calls = collect_tool_calls(messages, opts.preserve_recent_messages);
    let feats = extract_all_features(messages, &calls, &opts.goal);

    let comp = compact_with_mode(messages, Some(jev), &opts, ScorerMode::Jev)?;

    let mut call_by_id: HashMap<&str, (&str, String, usize)> = HashMap::new();
    for c in &calls {
        call_by_id.insert(
            c.id.as_str(),
            (
                c.tool.as_str(),
                summarize_tool_input(&c.input),
                c.result_chars,
            ),
        );
    }

    let mut scored = 0usize;
    let mut jev_kept = 0usize;
    let mut jev_dropped = 0usize;
    let mut agreed = 0usize;
    let mut false_drops = 0usize;
    let mut false_keeps = 0usize;
    let mut mismatches: Vec<RetuneMismatch> = Vec::new();

    for d in &comp.decisions {
        if d.reason == crate::compact::CallReason::Pinned {
            continue;
        }
        let Some(x) = feats.get(&d.id) else {
            continue;
        };
        scored += 1;
        let jev_keep = d.action != CallAction::DropCall;
        if jev_keep {
            jev_kept += 1;
        } else {
            jev_dropped += 1;
        }

        let (lc, lr) = weights.predict(x);
        let local_keep = lc >= opts.keep_threshold;
        if local_keep == jev_keep {
            agreed += 1;
        } else {
            let kind = if !local_keep && jev_keep {
                false_drops += 1;
                "false_drop"
            } else {
                false_keeps += 1;
                "false_keep"
            };
            let (tool, preview, chars) = call_by_id
                .get(d.id.as_str())
                .cloned()
                .unwrap_or((d.tool.as_str(), String::new(), 0));
            mismatches.push(RetuneMismatch {
                tool: tool.to_string(),
                input_preview: preview,
                chars,
                kind: kind.to_string(),
                local_call: lc,
                local_result: lr,
                jev_call: d.keep_call,
                jev_result: d.keep_result,
            });
        }
    }

    // Prioritize false drops (higher risk) then largest char impact
    mismatches.sort_by(|a, b| {
        let pa = if a.kind == "false_drop" { 0u8 } else { 1u8 };
        let pb = if b.kind == "false_drop" { 0u8 } else { 1u8 };
        pa.cmp(&pb).then_with(|| b.chars.cmp(&a.chars))
    });
    mismatches.truncate(top_mismatches);

    let agreement_pct = if scored > 0 {
        (agreed as f64 * 100.0) / scored as f64
    } else {
        100.0
    };

    Ok(RetuneSessionAudit {
        label: label.to_string(),
        format: format.to_string(),
        scored_calls: scored,
        jev_kept_calls: jev_kept,
        jev_dropped_calls: jev_dropped,
        jev_requests: comp.stats.requests,
        elapsed_ms: comp.stats.ms,
        agreement_pct,
        false_drops,
        false_keeps,
        top_mismatches: mismatches,
    })
}

pub fn render_retune_audit(audit: &RetuneSessionAudit) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "Local vs Jev audit ({} · {}): {} scored calls | Jev kept {} / dropped {} ({} req, {}ms)\n",
        audit.label,
        audit.format,
        audit.scored_calls,
        audit.jev_kept_calls,
        audit.jev_dropped_calls,
        audit.jev_requests,
        audit.elapsed_ms,
    ));
    out.push_str(&format!(
        "  agreement: {:.1}% | false drops: {} | false keeps: {}\n",
        audit.agreement_pct, audit.false_drops, audit.false_keeps
    ));
    if !audit.top_mismatches.is_empty() {
        out.push_str("  top disagreements (false drops shown first):\n");
        for m in &audit.top_mismatches {
            let tag = if m.kind == "false_drop" {
                "FALSE_DROP"
            } else {
                "FALSE_KEEP"
            };
            out.push_str(&format!(
                "    [{tag}] {:<14} local={:.2}/{:.2} vs jev={:.2}/{:.2} ({:>5} chars) {}\n",
                m.tool,
                m.local_call,
                m.local_result,
                m.jev_call,
                m.jev_result,
                format_k(m.chars),
                m.input_preview
            ));
        }
    }
    out
}

pub fn render_train_report(rep: &TrainReport) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "128B local scorer retune ({} total samples, {} held-out val):\n",
        rep.total_samples, rep.val_samples
    ));
    out.push_str(&format!(
        "  class balance:       call {} keep / {} drop · result {} keep / {} drop\n",
        rep.keep_call_samples,
        rep.drop_call_samples,
        rep.keep_result_samples,
        rep.drop_result_samples
    ));
    out.push_str(&format!(
        "  held-out Brier:      {:.4} -> {:.4}\n",
        rep.brier_before, rep.brier_after
    ));
    out.push_str(&format!(
        "  Jev call agreement:  {:.1}% -> {:.1}%\n",
        rep.agree_call_before * 100.0,
        rep.agree_call_after * 100.0
    ));
    out.push_str(&format!(
        "  Jev result agree:    {:.1}% -> {:.1}%\n",
        rep.agree_result_before * 100.0,
        rep.agree_result_after * 100.0
    ));
    out.push_str(&format!(
        "  false-drop rate:     {:.1}% -> {:.1}%\n",
        rep.false_drop_before * 100.0,
        rep.false_drop_after * 100.0
    ));
    if !rep.top_deltas.is_empty() {
        out.push_str("  top weight shifts:   ");
        let parts: Vec<String> = rep
            .top_deltas
            .iter()
            .take(4)
            .map(|d| format!("{}({:+.2}/{:+.2})", d.name, d.call_delta, d.result_delta))
            .collect();
        out.push_str(&parts.join(", "));
        out.push('\n');
    }
    match (&rep.saved_path, &rep.skipped_reason) {
        (Some(p), _) => out.push_str(&format!("  saved updated weights -> {}\n", p.display())),
        (None, Some(reason)) => out.push_str(&format!("  weights unchanged: {reason}\n")),
        (None, None) => out.push_str("  weights unchanged.\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compact::{Role, ToolResult, ToolUse};

    #[test]
    fn ranks_heaviest_tool_calls() {
        let msgs = vec![
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![
                    ToolUse {
                        tool_use_id: "1".into(),
                        tool: "read_file".into(),
                        input: serde_json::json!({"Path": "src/big.rs"}),
                        text: None,
                        is_error: false,
                    },
                    ToolUse {
                        tool_use_id: "2".into(),
                        tool: "run_command".into(),
                        input: serde_json::json!({"CommandLine": "cargo test"}),
                        text: None,
                        is_error: false,
                    },
                ],
                tool_results: vec![],
                step_index: Some(4),
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![
                    ToolResult {
                        tool_use_id: "1".into(),
                        text: "fn a() {} ".repeat(200),
                        is_error: false,
                    },
                    ToolResult {
                        tool_use_id: "2".into(),
                        text: "ok ".repeat(10),
                        is_error: false,
                    },
                ],
                step_index: Some(5),
            },
        ];
        let rep = build_xray(&msgs, 5);
        assert_eq!(rep.top_calls[0].tool, "read_file");
        assert_eq!(rep.top_calls[0].input_preview, "src/big.rs");
        assert!(rep.tool_bloat_pct > 95.0);
    }
}
