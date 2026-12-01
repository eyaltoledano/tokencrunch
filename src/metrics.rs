use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::plugin_data_dir;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case")]
pub enum MetricEvent {
    CmdDistill {
        ts: u64,
        raw_bytes: usize,
        out_bytes: usize,
        est_tokens_saved: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    ReadNarrow {
        ts: u64,
        total_lines: usize,
        kept_lines: usize,
        est_tokens_saved: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    RepeatReadBlocked {
        ts: u64,
        est_tokens_saved: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    GuardFired {
        ts: u64,
        guard: String,
        #[serde(default)]
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    FalseCutSuspected {
        ts: u64,
        cmd: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    LivePrune {
        ts: u64,
        pruned_results: usize,
        collapsed_edits: usize,
        pruned_images: usize,
        est_tokens_saved: usize,
    },
    JevAnchor {
        ts: u64,
        calls: usize,
        reduction_pct: usize,
        ms: u64,
    },
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct AgentMetrics {
    pub cmd_distills: usize,
    pub cmd_tokens_saved: usize,
    pub read_narrows: usize,
    pub read_tokens_saved: usize,
    pub repeat_reads_blocked: usize,
    pub repeat_read_tokens_saved: usize,
    pub loop_guards_fired: usize,
    pub false_cuts_suspected: usize,
    pub total_tokens_saved: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct SessionMetrics {
    pub cmd_distills: usize,
    pub cmd_raw_bytes: usize,
    pub cmd_out_bytes: usize,
    pub cmd_tokens_saved: usize,
    pub read_narrows: usize,
    pub read_total_lines: usize,
    pub read_kept_lines: usize,
    pub read_tokens_saved: usize,
    pub repeat_reads_blocked: usize,
    pub repeat_read_tokens_saved: usize,
    pub loop_guards_fired: usize,
    pub guard_fires_by_name: BTreeMap<String, usize>,
    pub false_cuts_suspected: usize,
    pub live_prune_passes: usize,
    pub live_prune_tokens_saved: usize,
    pub anchor_passes: usize,
    pub total_tokens_saved: usize,
    pub est_usd_sonnet: f64,
    pub est_usd_opus: f64,
    pub est_context_windows_saved: f64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_agent: BTreeMap<String, AgentMetrics>,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn metrics_path(conversation_id: &str) -> PathBuf {
    if !conversation_id.is_empty() {
        if let Some(home) = crate::config::home_dir() {
            for app_dir in ["antigravity-cli", "antigravity", "antigravity-ide"] {
                let brain = home.join(".gemini").join(app_dir).join("brain").join(conversation_id);
                if brain.is_dir() {
                    return brain.join("scratch/jev-metrics.jsonl");
                }
            }
        }
    }
    let cid = if conversation_id.is_empty() {
        "global"
    } else {
        conversation_id
    };
    plugin_data_dir().join("metrics").join(format!("{cid}.jsonl"))
}

pub fn record(conversation_id: &str, event: &MetricEvent) {
    let path = metrics_path(conversation_id);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(line) = serde_json::to_string(event) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

pub fn summarize(conversation_id: Option<&str>) -> SessionMetrics {
    let mut agg = SessionMetrics::default();
    let mut files: Vec<PathBuf> = Vec::new();
    match conversation_id {
        Some(cid) => files.push(metrics_path(cid)),
        None => {
            // 1. Global / proxy / Pi metrics in plugin_data_dir/metrics
            let dir = plugin_data_dir().join("metrics");
            if let Ok(rd) = fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                        files.push(p);
                    }
                }
            }
            // 2. Antigravity per-conversation brain/<id>/scratch/jev-metrics.jsonl
            if let Some(home) = crate::config::home_dir() {
                for app_dir in ["antigravity-cli", "antigravity", "antigravity-ide"] {
                    let brain_root = home.join(".gemini").join(app_dir).join("brain");
                    if let Ok(rd) = fs::read_dir(brain_root) {
                        for ent in rd.flatten() {
                            let mf = ent.path().join("scratch/jev-metrics.jsonl");
                            if mf.is_file() {
                                files.push(mf);
                            }
                        }
                    }
                }
            }
        }
    }

    for path in files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        for line in raw.lines() {
            let Ok(ev) = serde_json::from_str::<MetricEvent>(line) else {
                continue;
            };
            match ev {
                MetricEvent::CmdDistill {
                    raw_bytes,
                    out_bytes,
                    est_tokens_saved,
                    agent_id,
                    ..
                } => {
                    agg.cmd_distills += 1;
                    agg.cmd_raw_bytes += raw_bytes;
                    agg.cmd_out_bytes += out_bytes;
                    agg.cmd_tokens_saved += est_tokens_saved;
                    let key = agent_id.unwrap_or_else(|| "lead".to_string());
                    let a = agg.by_agent.entry(key).or_default();
                    a.cmd_distills += 1;
                    a.cmd_tokens_saved += est_tokens_saved;
                    a.total_tokens_saved += est_tokens_saved;
                }
                MetricEvent::ReadNarrow {
                    total_lines,
                    kept_lines,
                    est_tokens_saved,
                    agent_id,
                    ..
                } => {
                    agg.read_narrows += 1;
                    agg.read_total_lines += total_lines;
                    agg.read_kept_lines += kept_lines;
                    agg.read_tokens_saved += est_tokens_saved;
                    let key = agent_id.unwrap_or_else(|| "lead".to_string());
                    let a = agg.by_agent.entry(key).or_default();
                    a.read_narrows += 1;
                    a.read_tokens_saved += est_tokens_saved;
                    a.total_tokens_saved += est_tokens_saved;
                }
                MetricEvent::RepeatReadBlocked {
                    est_tokens_saved,
                    agent_id,
                    ..
                } => {
                    agg.repeat_reads_blocked += 1;
                    agg.repeat_read_tokens_saved += est_tokens_saved;
                    *agg.guard_fires_by_name
                        .entry("repeat_read_guard".to_string())
                        .or_insert(0) += 1;
                    let key = agent_id.unwrap_or_else(|| "lead".to_string());
                    let a = agg.by_agent.entry(key).or_default();
                    a.repeat_reads_blocked += 1;
                    a.repeat_read_tokens_saved += est_tokens_saved;
                    a.total_tokens_saved += est_tokens_saved;
                }
                MetricEvent::GuardFired {
                    guard, agent_id, ..
                } => {
                    *agg.guard_fires_by_name.entry(guard.clone()).or_insert(0) += 1;
                    if guard == "loop_guard" {
                        agg.loop_guards_fired += 1;
                        let key = agent_id.unwrap_or_else(|| "lead".to_string());
                        let a = agg.by_agent.entry(key).or_default();
                        a.loop_guards_fired += 1;
                    }
                }
                MetricEvent::FalseCutSuspected { agent_id, .. } => {
                    agg.false_cuts_suspected += 1;
                    let key = agent_id.unwrap_or_else(|| "lead".to_string());
                    let a = agg.by_agent.entry(key).or_default();
                    a.false_cuts_suspected += 1;
                }
                MetricEvent::LivePrune {
                    est_tokens_saved, ..
                } => {
                    agg.live_prune_passes += 1;
                    agg.live_prune_tokens_saved += est_tokens_saved;
                }
                MetricEvent::JevAnchor { .. } => {
                    agg.anchor_passes += 1;
                }
            }
        }
    }
    agg.total_tokens_saved = agg.cmd_tokens_saved
        + agg.read_tokens_saved
        + agg.repeat_read_tokens_saved
        + agg.live_prune_tokens_saved;
    // Reference uncached input pricing: ~$3 / 1M tok (Sonnet/Gemini Pro), ~$15 / 1M tok (Opus)
    agg.est_usd_sonnet = (agg.total_tokens_saved as f64) * 3.0 / 1_000_000.0;
    agg.est_usd_opus = (agg.total_tokens_saved as f64) * 15.0 / 1_000_000.0;
    agg.est_context_windows_saved = (agg.total_tokens_saved as f64) / 200_000.0;
    agg
}

/// Opportunistically removes cache/state/metrics files older than `max_age_secs`.
pub fn prune_old_cache(max_age_secs: u64) {
    let now = SystemTime::now();
    let root = plugin_data_dir();
    for sub in ["transcript-cache", "state", "metrics", "narrow-cache"] {
        let dir = root.join(sub);
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if let Ok(modified) = meta.modified() {
                if let Ok(age) = now.duration_since(modified) {
                    if age.as_secs() > max_age_secs {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_per_subagent_tokens_guards_and_false_cuts() {
        let sid = format!("test-metrics-subagent-{}", std::process::id());
        let p = metrics_path(&sid);
        let _ = fs::remove_file(&p);

        record(
            &sid,
            &MetricEvent::CmdDistill {
                ts: now_unix(),
                raw_bytes: 40_000,
                out_bytes: 2_000,
                est_tokens_saved: 9_500,
                agent_id: Some("builder-1".into()),
            },
        );
        record(
            &sid,
            &MetricEvent::GuardFired {
                ts: now_unix(),
                guard: "loop_guard".into(),
                detail: "ninja -C build".into(),
                agent_id: Some("builder-1".into()),
            },
        );
        record(
            &sid,
            &MetricEvent::FalseCutSuspected {
                ts: now_unix(),
                cmd: "ctest".into(),
                reason: "re-ran without edit".into(),
                agent_id: Some("builder-2".into()),
            },
        );

        let m = summarize(Some(&sid));
        assert_eq!(m.cmd_distills, 1);
        assert_eq!(m.loop_guards_fired, 1);
        assert_eq!(m.false_cuts_suspected, 1);
        assert_eq!(m.by_agent["builder-1"].total_tokens_saved, 9_500);
        assert_eq!(m.by_agent["builder-1"].loop_guards_fired, 1);
        assert_eq!(m.by_agent["builder-2"].false_cuts_suspected, 1);
        let _ = fs::remove_file(&p);
    }
}
