use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use crate::compact::{CallAction, CompactResult, Message, ToolResult, ToolUse};

const MAX_VERBATIM_SNIPPET_CHARS: usize = 6000;
const MAX_ANCHOR_DOC_CHARS: usize = 48_000;

/// Writes Jev's verbatim kept tool calls/outputs, key paths, and errors to a session artifact
/// (`<artifactDir>/jev-anchors.md`), which Antigravity's `/compact` deterministically preserves.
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
            for key in ["Path", "path", "file_path", "TargetFile"] {
                if let Some(p) = u.input.get(key).and_then(|v| v.as_str()) {
                    paths.insert(p.to_string());
                }
            }
        }
    }

    let pct = (result.stats.reduction_ratio() * 100.0).round() as usize;
    let mut md = String::with_capacity(8192);
    md.push_str("# Jev Verbatim Compaction Anchors\n\n");
    md.push_str(&format!(
        "- **Scored at**: ~{} tokens | **Tool bloat reduction**: {}% ({} kept, {} truncated, {} dropped, {} pinned) in {}ms ({} Jev req)\n",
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

    // Verbatim kept calls (high Jev keep_result score)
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
    if kept_count == 0 {
        md.push_str("*(none outside pinned recent window)*\n");
    }

    // Calls where Jev kept the call record but dropped the bulky result
    let truncated_calls: Vec<_> = result
        .decisions
        .iter()
        .filter(|d| d.action == CallAction::DropResult)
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
