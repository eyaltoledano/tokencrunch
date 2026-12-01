use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::config::plugin_data_dir;
use crate::jev::{noul_answer, JevAsker, JevQuestions, NoulQuestion};

const BLOCK_LINES: usize = 60;
const PADDING_LINES: usize = 10;
const SYMBOL_PADDING_LINES: usize = 35;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BLOCKS_FOR_JEV: usize = 45;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NarrowSuggestion {
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    #[serde(default)]
    pub via_local_fast_path: bool,
}

const BINARY_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "pdf", "mp4", "mov", "mp3", "wav", "zip",
    "gz", "tar", "tgz", "wasm", "pb", "bin", "exe", "dylib", "so", "a", "o", "ttf", "otf", "woff",
    "woff2",
];

fn is_probably_binary_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| BINARY_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn wants_whole_file(task: &str) -> bool {
    let lower = task.to_ascii_lowercase();
    lower.contains("entire file")
        || lower.contains("whole file")
        || lower.contains("full file")
        || lower.contains("review all")
        || lower.contains("audit the file")
        || lower.contains("line by line")
        || lower.contains("summarize the file")
        || wants_to_edit(&lower)
}

/// Returns true when the task indicates editing/patching so builders cutting exact patch
/// hunks always receive the full file rather than a narrowed slice.
pub fn wants_to_edit(lower_task: &str) -> bool {
    let words: Vec<&str> = lower_task
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| {
        matches!(
            *w,
            "edit"
                | "edits"
                | "editing"
                | "patch"
                | "patches"
                | "patching"
                | "hunk"
                | "hunks"
                | "modify"
                | "replace"
                | "rewrite"
                | "refactor"
                | "apply_patch"
                | "edit_file"
                | "write_file"
                | "diff"
                | "implement"
                | "update"
                | "fix"
        )
    })
}

/// Extracts high-signal code identifiers from a prompt (snake_case, SCREAMING_SNAKE,
/// camelCase/PascalCase, or backticked identifiers) for the <1ms local fast path.
fn extract_code_symbols(task: &str, file_stem: &str) -> Vec<String> {
    let mut syms: Vec<String> = Vec::new();
    let stem_lower = file_stem.to_ascii_lowercase();

    // 1. Backticked single identifiers
    let mut rest = task;
    while let Some(s) = rest.find('`') {
        let after = &rest[s + 1..];
        let Some(e) = after.find('`') else { break };
        let token = after[..e].trim();
        rest = &after[e + 1..];
        if token.len() >= 4
            && token.len() <= 64
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && token.to_ascii_lowercase() != stem_lower
            && !syms.iter().any(|x| x == token)
        {
            syms.push(token.to_string());
        }
    }

    // 2. Bare snake_case or camelCase identifiers in prompt text
    for raw_tok in task.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if raw_tok.len() < 5 || raw_tok.len() > 64 {
            continue;
        }
        let low = raw_tok.to_ascii_lowercase();
        if low == stem_lower
            || matches!(
                low.as_str(),
                "read_file" | "run_command" | "edit_file" | "write_file" | "startline" | "endline"
            )
        {
            continue;
        }
        let has_underscore = raw_tok.contains('_') && raw_tok.bytes().any(|b| b.is_ascii_alphabetic());
        let has_inner_upper = raw_tok
            .bytes()
            .skip(1)
            .any(|b| b.is_ascii_uppercase())
            && raw_tok.bytes().any(|b| b.is_ascii_lowercase());
        if (has_underscore || has_inner_upper) && !syms.iter().any(|x| x == raw_tok) {
            syms.push(raw_tok.to_string());
        }
    }

    syms
}

/// Zero-network <1ms fast path: if the user prompt names a specific symbol present in a tight
/// region of a large file, narrow directly without spending a Jev roundtrip.
fn try_local_symbol_narrow(
    lines: &[&str],
    task: &str,
    path: &Path,
    max_keep_ratio: f64,
) -> Option<NarrowSuggestion> {
    let total_lines = lines.len();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let symbols = extract_code_symbols(task, stem);
    if symbols.is_empty() {
        return None;
    }

    let mut hit_lines: Vec<usize> = Vec::new();
    for sym in &symbols {
        let mut sym_hits: Vec<usize> = Vec::new();
        for (idx, &line) in lines.iter().enumerate() {
            if line.contains(sym.as_str()) {
                sym_hits.push(idx + 1);
                if sym_hits.len() > 12 {
                    break;
                }
            }
        }
        // Only trust rare, high-signal symbols (1..=12 occurrences in the file)
        if !sym_hits.is_empty() && sym_hits.len() <= 12 {
            hit_lines.extend(sym_hits);
        }
    }

    if hit_lines.is_empty() {
        return None;
    }
    hit_lines.sort_unstable();
    let min_ln = *hit_lines.first().unwrap();
    let max_ln = *hit_lines.last().unwrap();
    let start_line = min_ln.saturating_sub(SYMBOL_PADDING_LINES).max(1);
    let end_line = (max_ln + SYMBOL_PADDING_LINES).min(total_lines);
    let span = end_line.saturating_sub(start_line) + 1;

    if (span as f64) / (total_lines as f64) > max_keep_ratio {
        return None;
    }

    Some(NarrowSuggestion {
        start_line,
        end_line,
        total_lines,
        via_local_fast_path: true,
    })
}

fn is_structural_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("pub fn ")
        || t.starts_with("fn ")
        || t.starts_with("async fn ")
        || t.starts_with("pub async fn ")
        || t.starts_with("pub struct ")
        || t.starts_with("struct ")
        || t.starts_with("pub enum ")
        || t.starts_with("enum ")
        || t.starts_with("impl ")
        || t.starts_with("impl<")
        || t.starts_with("pub trait ")
        || t.starts_with("trait ")
        || t.starts_with("export ")
        || t.starts_with("function ")
        || t.starts_with("async function ")
        || t.starts_with("class ")
        || t.starts_with("def ")
        || t.starts_with("async def ")
        || t.starts_with("interface ")
        || t.starts_with("type ")
        || t.starts_with("func ")
        || t.starts_with("namespace ")
        || t.starts_with("template<")
        || t.starts_with("kernel ")
        || t.starts_with("vertex ")
        || t.starts_with("fragment ")
        || t.starts_with("void ")
        || t.starts_with("static ")
        || t.starts_with("inline ")
        || t.starts_with("# ")
        || t.starts_with("## ")
        || t.starts_with("### ")
        || (t.starts_with('[') && t.ends_with(']') && t.len() <= 60)
}

#[derive(Debug, Serialize, Deserialize)]
struct NarrowCacheEntry {
    mtime_secs: u64,
    file_len: u64,
    #[serde(default)]
    content_hash: u64,
    suggestion: Option<NarrowSuggestion>,
}

pub fn fnv1a64_bytes(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv1a_hex(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in parts {
        for b in part.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Proactively narrows an un-ranged `read_file` call on a large file:
/// 1. Local <1ms exact-symbol fast path (zero network, works even offline).
/// 2. Local mtime+size+content-hash disk cache (2ms repeat hits).
/// 3. Semantic Jev `noul` block scoring when an `asker` is provided.
pub fn suggest_read_range(
    path: &Path,
    task: &str,
    asker: Option<&dyn JevAsker>,
    min_lines: usize,
    max_keep_ratio: f64,
    keep_threshold: f64,
) -> Result<Option<NarrowSuggestion>, String> {
    if task.trim().is_empty() || wants_whole_file(task) || is_probably_binary_path(path) {
        return Ok(None);
    }
    let meta = match fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => m,
        _ => return Ok(None),
    };
    if meta.len() < 4096 {
        return Ok(None);
    }

    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let content_hash = fnv1a64_bytes(raw.as_bytes());
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache_key = fnv1a_hex(&[&path.display().to_string(), task.trim()]);
    let cache_path = plugin_data_dir()
        .join("narrow-cache")
        .join(format!("{cache_key}.json"));
    if let Ok(cached_raw) = fs::read_to_string(&cache_path) {
        if let Ok(entry) = serde_json::from_str::<NarrowCacheEntry>(&cached_raw) {
            if entry.mtime_secs == mtime_secs
                && entry.file_len == meta.len()
                && entry.content_hash == content_hash
            {
                return Ok(entry.suggestion);
            }
        }
    }

    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    if total_lines <= min_lines {
        return Ok(None);
    }

    // Fast path: <1ms exact symbol hit (zero Jev latency/cost)
    if let Some(local) = try_local_symbol_narrow(&lines, task, path, max_keep_ratio) {
        return Ok(Some(local));
    }

    // Semantic path: ask Jev (or local Ettin-17M ONNX offline) over structural block outline
    let use_local_onnx = asker.is_none() && crate::rerank::is_available();
    if asker.is_none() && !use_local_onnx {
        return Ok(None);
    }

    let block_size = BLOCK_LINES.max((total_lines + MAX_BLOCKS_FOR_JEV - 1) / MAX_BLOCKS_FOR_JEV);

    struct BlockOutline {
        id: String,
        start_line: usize,
        end_line: usize,
        summary: String,
    }

    let mut blocks: Vec<BlockOutline> = Vec::new();
    let mut start = 0usize;
    while start < total_lines {
        let end = (start + block_size).min(total_lines);
        let mut sigs: Vec<String> = Vec::new();
        for (i, &l) in lines[start..end].iter().enumerate() {
            if is_structural_line(l) && sigs.len() < 8 {
                let preview: String = l.trim().chars().take(100).collect();
                sigs.push(format!("L{}: {preview}", start + i + 1));
            }
        }
        if sigs.is_empty() {
            for (i, &l) in lines[start..end].iter().enumerate() {
                let t = l.trim();
                if !t.is_empty() {
                    let preview: String = t.chars().take(100).collect();
                    sigs.push(format!("L{}: {preview}", start + i + 1));
                    if sigs.len() >= 3 {
                        break;
                    }
                }
            }
        }
        blocks.push(BlockOutline {
            id: format!("b{}", blocks.len() + 1),
            start_line: start + 1,
            end_line: end,
            summary: sigs.join(" | "),
        });
        start = end;
    }

    let mut kept_indices: Vec<usize> = Vec::new();
    if let Some(asker) = asker {
        let outline_json: Vec<_> = blocks
            .iter()
            .map(|b| {
                json!({
                    "id": b.id,
                    "lines": format!("{}-{}", b.start_line, b.end_line),
                    "outline": b.summary,
                })
            })
            .collect();

        let state = json!({
            "context": "A coding assistant is about to read a large file without specifying line bounds. Given the user's current task and the file's block outline, decide which blocks actually need to be read right now. If the task requires understanding the whole file, answer true for all blocks.",
            "file": path.display().to_string(),
            "total_lines": total_lines,
            "task": task.chars().take(600).collect::<String>(),
            "blocks": outline_json,
        });

        let mut questions: JevQuestions = BTreeMap::new();
        for b in &blocks {
            questions.insert(
                b.id.clone(),
                NoulQuestion::new(format!(
                    "Block {} (lines {}-{}) needs to be read for the user's current task",
                    b.id, b.start_line, b.end_line
                )),
            );
        }

        let resp = asker.ask(&state, &questions)?;
        for (idx, b) in blocks.iter().enumerate() {
            if let Ok(prob) = noul_answer(&resp.answers, &b.id) {
                if prob >= keep_threshold {
                    kept_indices.push(idx);
                }
            }
        }
    } else if use_local_onnx {
        let docs: Vec<String> = blocks
            .iter()
            .map(|b| format!("{} L{}-L{}: {}", path.display(), b.start_line, b.end_line, b.summary))
            .collect();
        if let Some(probs) = crate::rerank::score_docs_if_available(task, &docs) {
            for (idx, prob) in probs.into_iter().enumerate() {
                if prob >= keep_threshold {
                    kept_indices.push(idx);
                }
            }
        }
    }

    let suggestion = if kept_indices.is_empty() {
        None
    } else {
        let first_idx = *kept_indices.first().unwrap();
        let last_idx = *kept_indices.last().unwrap();
        let span_start = blocks[first_idx].start_line.saturating_sub(PADDING_LINES).max(1);
        let span_end = (blocks[last_idx].end_line + PADDING_LINES).min(total_lines);
        let span_lines = span_end.saturating_sub(span_start) + 1;
        if (span_lines as f64) / (total_lines as f64) > max_keep_ratio {
            None
        } else {
            Some(NarrowSuggestion {
                start_line: span_start,
                end_line: span_end,
                total_lines,
                via_local_fast_path: false,
            })
        }
    };

    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let cache_entry = NarrowCacheEntry {
        mtime_secs,
        file_len: meta.len(),
        content_hash,
        suggestion: suggestion.clone(),
    };
    if let Ok(j) = serde_json::to_string(&cache_entry) {
        let _ = fs::write(&cache_path, j);
    }

    Ok(suggestion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jev::{JevAnswer, JevResponse};

    struct FixedBlockJev {
        keep: Vec<&'static str>,
    }

    impl JevAsker for FixedBlockJev {
        fn ask(
            &self,
            _state: &serde_json::Value,
            questions: &JevQuestions,
        ) -> Result<JevResponse, String> {
            let mut answers = BTreeMap::new();
            for k in questions.keys() {
                let p = if self.keep.contains(&k.as_str()) {
                    0.9
                } else {
                    0.05
                };
                answers.insert(k.clone(), JevAnswer { noul: Some(p) });
            }
            Ok(JevResponse {
                model: Some("fake".into()),
                answers,
                usage: None,
            })
        }
    }

    #[test]
    fn skips_whole_file_review_and_edit_requests() {
        assert!(wants_whole_file("Please review the entire file carefully"));
        assert!(wants_whole_file("edit and patch target_calc to fix the crash"));
        assert!(!wants_whole_file("explain how target_calc works"));
    }

    #[test]
    fn local_symbol_fast_path_narrows_without_network() {
        let dir = std::env::temp_dir().join(format!("agy_jev_sym_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("big.rs");
        let mut text = String::new();
        for i in 1..=600 {
            if i == 250 {
                text.push_str("pub fn compute_pressure_gradient() -> f32 { 42.0 }\n");
            } else {
                text.push_str("    let x = 1 + 2 + 3 + 4 + 5;\n");
            }
        }
        fs::write(&file, text).unwrap();

        let sug = suggest_read_range(
            &file,
            "inspect NaN behavior in compute_pressure_gradient",
            None,
            300,
            0.55,
            0.5,
        )
        .unwrap()
        .expect("should narrow via local fast path");
        assert!(sug.via_local_fast_path);
        assert!(sug.start_line <= 250 && sug.end_line >= 250);
        assert!(sug.end_line - sug.start_line < 100);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn narrows_semantic_task_via_jev() {
        let dir = std::env::temp_dir().join(format!("agy_jev_narrow_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("big.rs");
        let mut text = String::new();
        for i in 1..=600 {
            if i % 60 == 1 {
                text.push_str(&format!("pub fn section_{i}() {{\n"));
            } else {
                text.push_str("    let x = 1 + 2 + 3 + 4 + 5;\n");
            }
        }
        fs::write(&file, text).unwrap();

        let jev = FixedBlockJev {
            keep: vec!["b4", "b5"],
        };
        let sug = suggest_read_range(
            &file,
            "check how authentication tokens are refreshed",
            Some(&jev),
            300,
            0.55,
            0.5,
        )
        .unwrap()
        .expect("should narrow");
        assert!(!sug.via_local_fast_path);
        assert_eq!(sug.start_line, 171);
        assert_eq!(sug.end_line, 310);

        let jev_wide = FixedBlockJev {
            keep: vec!["b1", "b10"],
        };
        let wide = suggest_read_range(
            &file,
            "check architecture across everything",
            Some(&jev_wide),
            300,
            0.55,
            0.5,
        )
        .unwrap();
        assert!(wide.is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
