use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::compact::{goal_from_messages, Message, ToolCall};
use crate::config::{home_dir, plugin_data_dir};

pub const NUM_FEATURES: usize = 16;

pub const FEATURE_NAMES: [&str; NUM_FEATURES] = [
    "bias",
    "recency",
    "is_error",
    "is_unresolved_error",
    "is_resolved_error",
    "is_superseded_read",
    "is_mutating_tool",
    "is_read_tool",
    "is_cmd_tool",
    "is_search_tool",
    "path_active",
    "goal_input_overlap",
    "goal_result_overlap",
    "log_result_size",
    "already_distilled",
    "is_early_anchor",
];

/// Minimum kept (`>=0.5`) AND dropped (`<0.5`) examples required before `train` will overwrite
/// weights automatically, preventing single-session all-drop collapse.
pub const MIN_CLASS_SAMPLES: usize = 10;

/// Penalize false drops (dropping something Jev kept) 2.5x harder than false keeps.
const FALSE_DROP_WEIGHT: f64 = 2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScorerMode {
    Hybrid,
    Local,
    Jev,
}

impl ScorerMode {
    pub fn parse_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "local" | "offline" => Self::Local,
            "jev" | "remote" => Self::Jev,
            _ => Self::Hybrid,
        }
    }
}

/// Tiny 128-byte in-binary logistic model (16 features × 2 heads: `keepCall` and `keepResult`).
/// Runs in <0.05ms with zero allocations, zero network, and zero dependencies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalScorerWeights {
    pub version: u32,
    pub trained_samples: usize,
    pub w_call: [f32; NUM_FEATURES],
    pub w_result: [f32; NUM_FEATURES],
}

impl Default for LocalScorerWeights {
    fn default() -> Self {
        // Feature order:
        //  0: bias
        //  1: recency (0..1)
        //  2: is_error
        //  3: is_unresolved_error
        //  4: is_resolved_error
        //  5: is_superseded_read
        //  6: is_mutating_tool (edit/write/apply_patch)
        //  7: is_read_tool
        //  8: is_cmd_tool
        //  9: is_search_tool
        // 10: path_active (path appears in recent messages or goal)
        // 11: goal_input_overlap (0..1)
        // 12: goal_result_overlap (0..1)
        // 13: log_result_size (ln(chars+1)/12)
        // 14: already_distilled
        // 15: is_early_anchor
        Self {
            version: 1,
            trained_samples: 0,
            w_call: [
                -0.65, // bias
                1.35,  // recency
                0.20,  // is_error
                1.65,  // is_unresolved_error
                -1.75, // is_resolved_error
                -1.85, // is_superseded_read
                1.25,  // is_mutating_tool
                -0.25, // is_read_tool
                -0.10, // is_cmd_tool
                -0.35, // is_search_tool
                1.35,  // path_active
                1.10,  // goal_input_overlap
                0.70,  // goal_result_overlap
                -0.15, // log_result_size
                0.20,  // already_distilled
                0.45,  // is_early_anchor
            ],
            w_result: [
                -1.15, // bias (stricter for keeping bulky verbatim output)
                1.25,  // recency
                0.35,  // is_error
                1.95,  // is_unresolved_error
                -2.25, // is_resolved_error
                -2.40, // is_superseded_read
                0.25,  // is_mutating_tool (edit results are usually tiny "ok")
                0.15,  // is_read_tool
                -0.20, // is_cmd_tool
                -0.15, // is_search_tool
                1.20,  // path_active
                0.80,  // goal_input_overlap
                1.45,  // goal_result_overlap
                -0.75, // log_result_size (penalize huge stale dumps)
                0.40,  // already_distilled
                0.30,  // is_early_anchor
            ],
        }
    }
}

impl LocalScorerWeights {
    pub fn weights_path() -> Option<PathBuf> {
        home_dir().map(|h| h.join(".gemini/config/tokencrunch-weights.json"))
    }

    pub fn load() -> Self {
        if let Some(home) = home_dir() {
            for rel in [
                ".gemini/config/tokencrunch-weights.json",
                ".gemini/config/agy-jev-compact-weights.json",
            ] {
                if let Ok(raw) = fs::read_to_string(home.join(rel)) {
                    if let Ok(w) = serde_json::from_str::<Self>(&raw) {
                        return w;
                    }
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::weights_path().ok_or_else(|| "HOME not set".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| format!("serialize: {e}"))?;
        fs::write(&path, json).map_err(|e| format!("write {}: {e}", path.display()))?;
        Ok(path)
    }

    pub fn reset() -> Result<Option<PathBuf>, String> {
        let Some(path) = Self::weights_path() else {
            return Ok(None);
        };
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
            Ok(Some(path))
        } else {
            Ok(None)
        }
    }

    #[inline]
    pub fn predict(&self, x: &[f32; NUM_FEATURES]) -> (f64, f64) {
        (sigmoid(dot(&self.w_call, x)), sigmoid(dot(&self.w_result, x)))
    }
}

#[inline]
fn dot(w: &[f32; NUM_FEATURES], x: &[f32; NUM_FEATURES]) -> f64 {
    let mut s = 0.0_f64;
    for i in 0..NUM_FEATURES {
        s += (w[i] as f64) * (x[i] as f64);
    }
    s
}

#[inline]
fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z.clamp(-20.0, 20.0)).exp())
}

fn extract_path(input: &serde_json::Value) -> Option<String> {
    for k in ["Path", "path", "file_path", "TargetFile"] {
        if let Some(s) = input.get(k).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "write_file"
            | "Edit"
            | "Write"
            | "edit"
            | "write"
            | "apply_patch"
            | "multi_replace_file_content"
    )
}

fn is_read_tool(name: &str) -> bool {
    matches!(name, "read_file" | "Read" | "read" | "view_file")
}

fn is_cmd_tool(name: &str) -> bool {
    matches!(name, "run_command" | "Bash" | "bash" | "shell" | "exec_command")
}

fn is_search_tool(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("search") || l.contains("grep") || l.contains("find") || l.contains("query")
}

fn keyword_set(text: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "have", "what", "when",
        "where", "just", "make", "sure", "also", "then", "than", "your", "file", "code",
    ];
    let mut set = HashSet::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            if cur.len() >= 3 && !STOP.contains(&cur.as_str()) {
                set.insert(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 3 && !STOP.contains(&cur.as_str()) {
        set.insert(cur);
    }
    set
}

fn overlap_ratio(goal_words: &HashSet<String>, text: &str) -> f32 {
    if goal_words.is_empty() || text.is_empty() {
        return 0.0;
    }
    let sample: String = text.chars().take(2000).collect();
    let lower = sample.to_ascii_lowercase();
    let hits = goal_words.iter().filter(|w| lower.contains(w.as_str())).count();
    let denom = goal_words.len().min(10) as f32;
    (hits as f32 / denom).min(1.0)
}

/// Extracts the 16 numeric features for every `ToolCall` in one linear pass (<0.1ms).
pub fn extract_all_features(
    messages: &[Message],
    calls: &[ToolCall],
    goal_override: &str,
) -> HashMap<String, [f32; NUM_FEATURES]> {
    let goal = if goal_override.is_empty() {
        goal_from_messages(messages)
    } else {
        goal_override.to_string()
    };
    let goal_words = keyword_set(&goal);
    let total_msgs = messages.len().max(1) as f32;

    // Index tool results by tool_use_id
    let mut results_by_id: HashMap<&str, &str> = HashMap::new();
    for m in messages {
        for r in &m.tool_results {
            results_by_id.insert(r.tool_use_id.as_str(), r.text.as_str());
        }
    }

    // Track last message index touching each file path, and last successful cmd index
    let mut latest_path_idx: HashMap<String, usize> = HashMap::new();
    let mut latest_ok_cmd_idx: Option<usize> = None;
    for c in calls {
        if let Some(p) = extract_path(&c.input) {
            let entry = latest_path_idx.entry(p).or_insert(0);
            *entry = (*entry).max(c.call_index);
        }
        if is_cmd_tool(&c.tool) && !c.is_error {
            latest_ok_cmd_idx = Some(latest_ok_cmd_idx.map_or(c.call_index, |m| m.max(c.call_index)));
        }
    }

    // Paths mentioned in the last 6 messages or in the goal
    let recent_start = messages.len().saturating_sub(6);
    let mut recent_text = goal.clone();
    for m in &messages[recent_start..] {
        recent_text.push('\n');
        recent_text.push_str(&m.text);
        for u in &m.tool_uses {
            if let Some(p) = extract_path(&u.input) {
                recent_text.push(' ');
                recent_text.push_str(&p);
            }
        }
    }
    let recent_lower = recent_text.to_ascii_lowercase();

    let mut out = HashMap::with_capacity(calls.len());
    for c in calls {
        let recency = (c.call_index as f32) / total_msgs;
        let is_err = if c.is_error { 1.0 } else { 0.0 };
        let path = extract_path(&c.input);
        let is_resolved_err = if !c.is_error {
            0.0
        } else if is_cmd_tool(&c.tool) && latest_ok_cmd_idx.map(|idx| idx > c.call_index).unwrap_or(false) {
            1.0
        } else if path
            .as_deref()
            .and_then(|p| latest_path_idx.get(p))
            .map(|&last| last > c.call_index)
            .unwrap_or(false)
        {
            1.0
        } else if recency < 0.65 {
            1.0
        } else {
            0.0
        };
        let is_unresolved_err = if c.is_error && is_resolved_err == 0.0 {
            1.0
        } else {
            0.0
        };
        let is_superseded_read = if is_read_tool(&c.tool) {
            path.as_deref()
                .and_then(|p| latest_path_idx.get(p))
                .map(|&last| if last > c.call_index { 1.0 } else { 0.0 })
                .unwrap_or(0.0)
        } else {
            0.0
        };

        let path_active = path
            .as_deref()
            .map(|p| {
                let fname = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
                if recent_lower.contains(&p.to_ascii_lowercase()) || recent_lower.contains(&fname) {
                    1.0
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);

        let inp_str = serde_json::to_string(&c.input).unwrap_or_default();
        let res_str = results_by_id.get(c.tool_use_id.as_str()).copied().unwrap_or("");
        let goal_inp = overlap_ratio(&goal_words, &inp_str);
        let goal_res = overlap_ratio(&goal_words, res_str);
        let log_size = ((c.result_chars as f32 + 1.0).ln() / 12.0).min(1.2);
        let already_distilled = if res_str.contains("[tokencrunch:") || res_str.contains("[agy-jev-compact:") {
            1.0
        } else {
            0.0
        };
        let is_early_anchor = if recency < 0.15 && is_superseded_read == 0.0 {
            1.0
        } else {
            0.0
        };

        let feats: [f32; NUM_FEATURES] = [
            1.0,
            recency,
            is_err,
            is_unresolved_err,
            is_resolved_err,
            is_superseded_read,
            if is_mutating_tool(&c.tool) { 1.0 } else { 0.0 },
            if is_read_tool(&c.tool) { 1.0 } else { 0.0 },
            if is_cmd_tool(&c.tool) { 1.0 } else { 0.0 },
            if is_search_tool(&c.tool) { 1.0 } else { 0.0 },
            path_active,
            goal_inp,
            goal_res,
            log_size,
            already_distilled,
            is_early_anchor,
        ];
        out.insert(c.id.clone(), feats);
    }

    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillSample {
    pub x: [f32; NUM_FEATURES],
    pub y_call: f32,
    pub y_result: f32,
}

pub fn samples_path() -> PathBuf {
    plugin_data_dir().join("distill").join("samples.jsonl")
}

/// Logs numeric-only feature vectors + Jev teacher labels (zero raw code/text stored)
/// so `tokencrunch train` can calibrate the local scorer to your real sessions.
pub fn record_distill_samples(samples: &[DistillSample]) {
    if samples.is_empty() {
        return;
    }
    let path = samples_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    for s in samples {
        if let Ok(line) = serde_json::to_string(s) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FeatureDelta {
    pub name: String,
    pub call_delta: f32,
    pub result_delta: f32,
}

#[derive(Debug, Serialize)]
pub struct TrainReport {
    pub total_samples: usize,
    pub val_samples: usize,
    pub keep_call_samples: usize,
    pub drop_call_samples: usize,
    pub keep_result_samples: usize,
    pub drop_result_samples: usize,
    pub brier_before: f64,
    pub brier_after: f64,
    pub agree_call_before: f64,
    pub agree_call_after: f64,
    pub agree_result_before: f64,
    pub agree_result_after: f64,
    pub false_drop_before: f64,
    pub false_drop_after: f64,
    pub top_deltas: Vec<FeatureDelta>,
    pub skipped_reason: Option<String>,
    pub saved_path: Option<PathBuf>,
}

/// Pure-Rust L2-regularized logistic regression distillation from logged Jev decisions.
/// Uses an 80/20 held-out chronological split, asymmetric false-drop penalty (2.5x),
/// and a class-balance guard (requires both keep & drop examples) before saving weights.
pub fn train_from_samples(force_save: bool) -> Result<TrainReport, String> {
    let path = samples_path();
    let raw = fs::read_to_string(&path).map_err(|_| {
        format!(
            "no Jev distillation samples found yet at {} (run `compact` or `xray --retune` first)",
            path.display()
        )
    })?;

    let samples: Vec<DistillSample> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<DistillSample>(l).ok())
        .collect();
    train_from_slice(&samples, force_save)
}

pub fn train_from_slice(samples: &[DistillSample], force_save: bool) -> Result<TrainReport, String> {
    if samples.len() < 20 {
        return Err(format!(
            "need at least 20 Jev-labeled samples to train safely (currently have {})",
            samples.len()
        ));
    }

    let keep_call_samples = samples.iter().filter(|s| s.y_call >= 0.5).count();
    let drop_call_samples = samples.len() - keep_call_samples;
    let keep_result_samples = samples.iter().filter(|s| s.y_result >= 0.5).count();
    let drop_result_samples = samples.len() - keep_result_samples;

    let balanced = keep_call_samples >= MIN_CLASS_SAMPLES
        && drop_call_samples >= MIN_CLASS_SAMPLES
        && keep_result_samples >= MIN_CLASS_SAMPLES
        && drop_result_samples >= MIN_CLASS_SAMPLES;

    let split = (samples.len() * 4) / 5;
    let (train, val) = samples.split_at(split);

    let baseline = LocalScorerWeights::load();
    let (brier_before, agree_call_before, agree_result_before, false_drop_before) =
        eval_weights(&baseline, val);

    let mut candidate = baseline.clone();
    fit_head(&mut candidate.w_call, train, |s| s.y_call as f64);
    fit_head(&mut candidate.w_result, train, |s| s.y_result as f64);
    candidate.trained_samples = samples.len();

    let (brier_after, agree_call_after, agree_result_after, false_drop_after) =
        eval_weights(&candidate, val);
    let improved = brier_after + 1e-4 < brier_before
        && false_drop_after <= false_drop_before + 0.05;

    let mut top_deltas: Vec<FeatureDelta> = (0..NUM_FEATURES)
        .map(|i| FeatureDelta {
            name: FEATURE_NAMES[i].to_string(),
            call_delta: candidate.w_call[i] - baseline.w_call[i],
            result_delta: candidate.w_result[i] - baseline.w_result[i],
        })
        .collect();
    top_deltas.sort_by(|a, b| {
        let ma = a.call_delta.abs().max(a.result_delta.abs());
        let mb = b.call_delta.abs().max(b.result_delta.abs());
        mb.partial_cmp(&ma).unwrap_or(std::cmp::Ordering::Equal)
    });
    top_deltas.truncate(6);

    let (saved_path, skipped_reason) = if !balanced && !force_save {
        (
            None,
            Some(format!(
                "class-balance guard: need >= {MIN_CLASS_SAMPLES} kept AND dropped examples for both call/result (have call {keep_call_samples} keep / {drop_call_samples} drop, result {keep_result_samples} keep / {drop_result_samples} drop). Run `xray --retune --all` across more sessions or pass --force."
            )),
        )
    } else if improved || force_save {
        (Some(candidate.save()?), None)
    } else {
        (
            None,
            Some(
                "held-out Brier did not improve (or false-drop rate regressed); kept existing weights (pass --force to save anyway)"
                    .to_string(),
            ),
        )
    };

    Ok(TrainReport {
        total_samples: samples.len(),
        val_samples: val.len(),
        keep_call_samples,
        drop_call_samples,
        keep_result_samples,
        drop_result_samples,
        brier_before,
        brier_after,
        agree_call_before,
        agree_call_after,
        agree_result_before,
        agree_result_after,
        false_drop_before,
        false_drop_after,
        top_deltas,
        skipped_reason,
        saved_path,
    })
}

fn fit_head(w: &mut [f32; NUM_FEATURES], train: &[DistillSample], label: impl Fn(&DistillSample) -> f64) {
    let lr = 0.12_f64;
    let l2 = 0.02_f64;
    let mut wf = [0.0_f64; NUM_FEATURES];
    for i in 0..NUM_FEATURES {
        wf[i] = w[i] as f64;
    }

    for _epoch in 0..250 {
        let mut grad = [0.0_f64; NUM_FEATURES];
        let mut w_sum = 0.0_f64;
        for s in train {
            let mut z = 0.0_f64;
            for i in 0..NUM_FEATURES {
                z += wf[i] * (s.x[i] as f64);
            }
            let p = sigmoid(z);
            let y = label(s);
            let sample_w = if y >= 0.5 { FALSE_DROP_WEIGHT } else { 1.0 };
            let err = (p - y) * sample_w;
            w_sum += sample_w;
            for i in 0..NUM_FEATURES {
                grad[i] += err * (s.x[i] as f64);
            }
        }
        let denom = w_sum.max(1.0);
        for i in 0..NUM_FEATURES {
            let reg = if i == 0 { 0.0 } else { l2 * wf[i] };
            wf[i] -= lr * (grad[i] / denom + reg);
        }
    }

    for i in 0..NUM_FEATURES {
        w[i] = wf[i] as f32;
    }
}

fn eval_weights(w: &LocalScorerWeights, val: &[DistillSample]) -> (f64, f64, f64, f64) {
    if val.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut brier = 0.0_f64;
    let mut ok_call = 0usize;
    let mut ok_res = 0usize;
    let mut pos_total = 0usize;
    let mut false_drops = 0usize;
    for s in val {
        let (pc, pr) = w.predict(&s.x);
        let yc = s.y_call as f64;
        let yr = s.y_result as f64;
        brier += (pc - yc).powi(2) + (pr - yr).powi(2);
        if (pc >= 0.5) == (yc >= 0.5) {
            ok_call += 1;
        }
        if (pr >= 0.5) == (yr >= 0.5) {
            ok_res += 1;
        }
        if yc >= 0.5 {
            pos_total += 1;
            if pc < 0.5 {
                false_drops += 1;
            }
        }
        if yr >= 0.5 {
            pos_total += 1;
            if pr < 0.5 {
                false_drops += 1;
            }
        }
    }
    let n = val.len() as f64;
    let fd_rate = if pos_total > 0 {
        false_drops as f64 / pos_total as f64
    } else {
        0.0
    };
    (brier / (2.0 * n), ok_call as f64 / n, ok_res as f64 / n, fd_rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compact::{collect_tool_calls, Role, ToolResult, ToolUse};

    #[test]
    fn local_scorer_drops_superseded_reads_and_keeps_unresolved_errors() {
        let msgs = vec![
            Message {
                role: Role::User,
                text: "Fix solver NaN in src/solver.rs".into(),
                tool_uses: vec![],
                tool_results: vec![],
                step_index: Some(0),
            },
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![ToolUse {
                    tool_use_id: "u1".into(),
                    tool: "read_file".into(),
                    input: serde_json::json!({"Path": "src/old.rs"}),
                    text: None,
                    is_error: false,
                }],
                tool_results: vec![],
                step_index: Some(1),
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![ToolResult {
                    tool_use_id: "u1".into(),
                    text: "x".repeat(8000),
                    is_error: false,
                }],
                step_index: Some(2),
            },
            // Superseded read of same file
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![ToolUse {
                    tool_use_id: "u2".into(),
                    tool: "read_file".into(),
                    input: serde_json::json!({"Path": "src/old.rs"}),
                    text: None,
                    is_error: false,
                }],
                tool_results: vec![],
                step_index: Some(3),
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![ToolResult {
                    tool_use_id: "u2".into(),
                    text: "x".repeat(500),
                    is_error: false,
                }],
                step_index: Some(4),
            },
            // Unresolved error on solver
            Message {
                role: Role::Assistant,
                text: String::new(),
                tool_uses: vec![ToolUse {
                    tool_use_id: "u3".into(),
                    tool: "run_command".into(),
                    input: serde_json::json!({"CommandLine": "cargo test solver"}),
                    text: None,
                    is_error: false,
                }],
                tool_results: vec![],
                step_index: Some(5),
            },
            Message {
                role: Role::User,
                text: String::new(),
                tool_uses: vec![],
                tool_results: vec![ToolResult {
                    tool_use_id: "u3".into(),
                    text: "error: NaN in src/solver.rs".into(),
                    is_error: true,
                }],
                step_index: Some(6),
            },
        ];

        let calls = collect_tool_calls(&msgs, 0);
        let feats = extract_all_features(&msgs, &calls, "");
        let w = LocalScorerWeights::default();

        let (c1, r1) = w.predict(&feats["t1"]);
        let (c3, r3) = w.predict(&feats["t3"]);
        assert!(c1 < 0.35 && r1 < 0.20, "superseded big read should drop: c1={c1}, r1={r1}");
        assert!(c3 > 0.70 && r3 > 0.70, "unresolved solver error should keep: c3={c3}, r3={r3}");
    }

    #[test]
    fn class_balance_guard_blocks_all_drop_collapse() {
        let mut samples = Vec::new();
        for _ in 0..40 {
            let mut x = [0.0_f32; NUM_FEATURES];
            x[0] = 1.0;
            x[1] = 0.5;
            samples.push(DistillSample {
                x,
                y_call: 0.0,
                y_result: 0.0,
            });
        }
        let rep = train_from_slice(&samples, false).expect("train report");
        assert!(rep.saved_path.is_none(), "must not save on all-drop dataset");
        assert!(
            rep.skipped_reason
                .as_deref()
                .unwrap_or("")
                .contains("class-balance guard"),
            "expected class-balance guard message, got {:?}",
            rep.skipped_reason
        );
    }
}
