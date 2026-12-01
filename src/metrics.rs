use serde::{Deserialize, Serialize};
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
    },
    ReadNarrow {
        ts: u64,
        total_lines: usize,
        kept_lines: usize,
        est_tokens_saved: usize,
    },
    JevAnchor {
        ts: u64,
        calls: usize,
        reduction_pct: usize,
        ms: u64,
    },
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
    pub anchor_passes: usize,
    pub total_tokens_saved: usize,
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
    let files: Vec<PathBuf> = match conversation_id {
        Some(cid) => vec![metrics_path(cid)],
        None => {
            let dir = plugin_data_dir().join("metrics");
            fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
                .collect()
        }
    };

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
                    ..
                } => {
                    agg.cmd_distills += 1;
                    agg.cmd_raw_bytes += raw_bytes;
                    agg.cmd_out_bytes += out_bytes;
                    agg.cmd_tokens_saved += est_tokens_saved;
                }
                MetricEvent::ReadNarrow {
                    total_lines,
                    kept_lines,
                    est_tokens_saved,
                    ..
                } => {
                    agg.read_narrows += 1;
                    agg.read_total_lines += total_lines;
                    agg.read_kept_lines += kept_lines;
                    agg.read_tokens_saved += est_tokens_saved;
                }
                MetricEvent::JevAnchor { .. } => {
                    agg.anchor_passes += 1;
                }
            }
        }
    }
    agg.total_tokens_saved = agg.cmd_tokens_saved + agg.read_tokens_saved;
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
