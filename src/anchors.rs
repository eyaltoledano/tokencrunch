use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use crate::compact::{CallAction, CompactResult, Message, ToolResult, ToolUse};
use crate::distill::is_metric_line;

const MAX_VERBATIM_SNIPPET_CHARS: usize = 6000;
const MAX_ANCHOR_DOC_CHARS: usize = 48_000;

/// Filters out low-signal stubs (binary image placeholders, background-task launch notices,
/// trivial pwd/ls calls) that waste anchor budget without carrying real state.
fn is_anchor_noise(u: &ToolUse, res_text: &str) -> bool {
    if res_text.contains("Showing binary file of type image/")
        || res_text.contains("Tool is running as a background task")
    {
        return true;
    }
    if matches!(u.tool.as_str(), "run_command" | "Bash" | "bash" | "shell") {
        let cmd = u
            .input
            .get("CommandLine")
            .or_else(|| u.input.get("command"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let first = cmd.split_whitespace().next().unwrap_or("");
        if matches!(first, "pwd" | "ls" | "which" | "whoami" | "date") && res_text.len() < 400 {
            return true;
        }
    }
    false
}

/// Writes verbatim kept tool calls/outputs, key earlier metric/benchmark findings, and active
/// paths to a session artifact (`<artifactDir>/jev-anchors.md`), which Antigravity's `/compact`
/// deterministically preserves.
pub fn write_anchors_artifact(
    result: &CompactResult,
    original_messages: &[Message],
    out_path: &Path,
    tokens_seen: usize,
) -> Result<String, String> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create artifact dir: {e}"))?;
    }

    // Index original tool uses & results by tool_use_id
    let mut uses_by_id: HashMap<&str, &ToolUse> = HashMap::new();
    let mut results_by_id: HashMap<&str, &ToolResult> = HashMap::new();
    for m in original_messages {
        for u in &m.tool_uses {
            uses_by_id.insert(u.tool_use_id.as_str(), u);
        }
        for r in &m.tool_results {
            results_by_id.insert(r.tool_use_id.as_str(), r);
        }
    }

    let mut paths: BTreeSet<String> = BTreeSet::new();
    for d in &result.decisions {
        if d.action == CallAction::DropCall {
            continue;
        }
        if let Some(u) = uses_by_id.get(d.tool_use_id.as_str()) {
            let res_text = results_by_id
                .get(d.tool_use_id.as_str())
                .map(|r| r.text.as_str())
                .unwrap_or("");
            if is_anchor_noise(u, res_text) {
                continue;
            }
            for key in ["Path", "path", "file_path", "TargetFile"] {
                if let Some(p) = u.input.get(key).and_then(|v| v.as_str()) {
                    paths.insert(p.to_string());
                }
            }
        }
    }

    let pct = (result.stats.reduction_ratio() * 100.0).round() as usize;
    let mut md = String::with_capacity(8192);
    md.push_str("# TokenCrunch Verbatim Compaction Anchors\n\n");
    md.push_str(&format!(
        "- **Scored at**: ~{} tokens | **Tool bloat reduction**: {}% ({} kept, {} truncated, {} dropped, {} pinned) in {}ms ({} API req)\n",
        tokens_seen,
        pct,
        result.stats.kept,
        result.stats.results_dropped,
        result.stats.calls_dropped,
        result.stats.pinned,
        result.stats.ms,
        result.stats.requests,
    ));

    if !paths.is_empty() {
        md.push_str("\n## Active File Paths\n");
        for p in &paths {
            md.push_str(&format!("- `{p}`\n"));
        }
    }

    // Key quantitative measurements & earlier findings salvaged from dropped/truncated calls
    let mut salvaged_metrics: Vec<String> = Vec::new();
    let mut seen_metrics: BTreeSet<String> = BTreeSet::new();
    for d in &result.decisions {
        if d.action == CallAction::Keep {
            continue;
        }
        let Some(u) = uses_by_id.get(d.tool_use_id.as_str()) else {
            continue;
        };
        let Some(r) = results_by_id.get(d.tool_use_id.as_str()) else {
            continue;
        };
        if is_anchor_noise(u, &r.text) {
            continue;
        }
        for line in r.text.lines() {
            let trimmed = line.trim();
            if is_metric_line(trimmed) && seen_metrics.insert(trimmed.to_string()) {
                salvaged_metrics.push(format!("- **{}** `{}`: {}", d.id, d.tool, trimmed));
                if salvaged_metrics.len() >= 24 {
                    break;
                }
            }
        }
        if salvaged_metrics.len() >= 24 {
            break;
        }
    }
    if !salvaged_metrics.is_empty() {
        md.push_str("\n## Key Earlier Measurements & Benchmarks\n");
        for m in &salvaged_metrics {
            md.push_str(m);
            md.push('\n');
        }
    }

    // Verbatim kept calls (excluding binary image stubs & background-launch noise)
    md.push_str("\n## Verbatim Kept Tool Outputs\n");
    let mut kept_count = 0usize;
    for d in &result.decisions {
        if d.action != CallAction::Keep {
            continue;
        }
        if md.len() >= MAX_ANCHOR_DOC_CHARS {
            md.push_str("\n*(additional kept calls omitted to stay within anchor budget)*\n");
            break;
        }
        let Some(u) = uses_by_id.get(d.tool_use_id.as_str()) else {
            continue;
        };
        let res_text = results_by_id
            .get(d.tool_use_id.as_str())
            .map(|r| r.text.as_str())
            .unwrap_or("");
        if is_anchor_noise(u, res_text) {
            continue;
        }
        let input_str = serde_json::to_string(&u.input).unwrap_or_default();
        let input_preview: String = input_str.chars().take(300).collect();

        md.push_str(&format!(
            "\n### {} `{}` (keepResult={:.2})\n",
            d.id, d.tool, d.keep_result
        ));
        md.push_str(&format!("- Input: `{input_preview}`\n"));
        if !res_text.is_empty() {
            let snippet: String = res_text.chars().take(MAX_VERBATIM_SNIPPET_CHARS).collect();
            md.push_str("```text\n");
            md.push_str(&snippet);
            if res_text.chars().count() > MAX_VERBATIM_SNIPPET_CHARS {
                md.push_str("\n… [clipped]");
            }
            md.push_str("\n```\n");
        }
        kept_count += 1;
    }

    // If scorer dropped everything earlier, surface top 5 highest-scoring non-noise earlier calls
    if kept_count == 0 {
        let mut earlier: Vec<_> = result
            .decisions
            .iter()
            .filter(|d| {
                d.action != CallAction::Keep
                    && d.reason != crate::compact::CallReason::Pinned
                    && uses_by_id
                        .get(d.tool_use_id.as_str())
                        .map(|u| {
                            let rt = results_by_id
                                .get(d.tool_use_id.as_str())
                                .map(|r| r.text.as_str())
                                .unwrap_or("");
                            !is_anchor_noise(u, rt)
                        })
                        .unwrap_or(false)
            })
            .collect();
        earlier.sort_by(|a, b| {
            b.keep_call
                .partial_cmp(&a.keep_call)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if !earlier.is_empty() {
            md.push_str("*(none above threshold; top earlier non-noise calls preserved below)*\n");
            for d in earlier.into_iter().take(5) {
                if let Some(u) = uses_by_id.get(d.tool_use_id.as_str()) {
                    let input_str = serde_json::to_string(&u.input).unwrap_or_default();
                    let preview: String = input_str.chars().take(200).collect();
                    md.push_str(&format!(
                        "- **{}** `{}` `{}` (score={:.2})\n",
                        d.id, d.tool, preview, d.keep_call
                    ));
                }
            }
        } else {
            md.push_str("*(none outside pinned recent window)*\n");
        }
    }

    // Calls where scorer kept the call record but dropped the bulky result
    let truncated_calls: Vec<_> = result
        .decisions
        .iter()
        .filter(|d| d.action == CallAction::DropResult)
        .filter(|d| {
            uses_by_id
                .get(d.tool_use_id.as_str())
                .map(|u| {
                    let rt = results_by_id
                        .get(d.tool_use_id.as_str())
                        .map(|r| r.text.as_str())
                        .unwrap_or("");
                    !is_anchor_noise(u, rt)
                })
                .unwrap_or(false)
        })
        .collect();
    if !truncated_calls.is_empty() {
        md.push_str("\n## Retained Call Log (Outputs Dropped)\n");
        for d in truncated_calls {
            if let Some(u) = uses_by_id.get(d.tool_use_id.as_str()) {
                let input_str = serde_json::to_string(&u.input).unwrap_or_default();
                let preview: String = input_str.chars().take(200).collect();
                md.push_str(&format!(
                    "- **{}** `{}` `{}` (keepCall={:.2})\n",
                    d.id, d.tool, preview, d.keep_call
                ));
            }
        }
    }

    fs::write(out_path, &md)
        .map_err(|e| format!("failed writing {}: {e}", out_path.display()))?;
    Ok(md)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compact::{CallDecision, CallReason, CompactStats, Role};

    #[test]
    fn filters_image_stubs_and_salvages_earlier_psnr_metrics() {
        let msgs = vec![
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![
                    ToolUse {
                        tool_use_id: "u1".into(),
                        tool: "run_command".into(),
                        input: serde_json::json!({"CommandLine": "./spatial_test --archer"}),
                        text: None,
                        is_error: false,
                    },
                    ToolUse {
                        tool_use_id: "u2".into(),
                        tool: "read_file".into(),
                        input: serde_json::json!({"Path": "/tmp/render.png"}),
                        text: None,
                        is_error: false,
                    },
                ],
                tool_results: vec![],
                step_index: Some(1),
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![
                    ToolResult {
                        tool_use_id: "u1".into(),
                        text: "Archer baseline PSNR=31.42 dB SSIM=0.961\n".into(),
                        is_error: false,
                    },
                    ToolResult {
                        tool_use_id: "u2".into(),
                        text: "Showing binary file of type image/png (120 KB)".into(),
                        is_error: false,
                    },
                ],
                step_index: Some(2),
            },
        ];

        let comp = CompactResult {
            messages: msgs.clone(),
            decisions: vec![
                CallDecision {
                    id: "t1".into(),
                    tool_use_id: "u1".into(),
                    tool: "run_command".into(),
                    keep_call: 0.35,
                    keep_result: 0.20,
                    action: CallAction::DropCall,
                    reason: CallReason::CallDropped,
                },
                CallDecision {
                    id: "t2".into(),
                    tool_use_id: "u2".into(),
                    tool: "read_file".into(),
                    keep_call: 1.0,
                    keep_result: 1.0,
                    action: CallAction::Keep,
                    reason: CallReason::Pinned,
                },
            ],
            stats: CompactStats {
                messages_before: 2,
                messages_after: 2,
                chars_before: 1000,
                chars_after: 500,
                calls: 2,
                kept: 1,
                results_dropped: 0,
                calls_dropped: 1,
                pinned: 1,
                state_tokens: 100,
                state_stage: "local".into(),
                requests: 0,
                local_resolved: 1,
                jev_resolved: 0,
                ms: 5,
            },
        };

        let out_path = std::env::temp_dir().join(format!("tc_anchors_{}.md", std::process::id()));
        let md = write_anchors_artifact(&comp, &msgs, &out_path, 200_000).unwrap();
        let _ = fs::remove_file(&out_path);

        assert!(!md.contains("image/png"), "image stub must be filtered out: {md}");
        assert!(
            md.contains("Archer baseline PSNR=31.42 dB"),
            "earlier PSNR metric must be salvaged: {md}"
        );
    }
}
