use serde::Serialize;
use std::collections::HashMap;

use crate::compact::{estimate_tokens, Message};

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
