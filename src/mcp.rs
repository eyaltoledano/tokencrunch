use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::{plugin_data_dir, Config};
use crate::distill::{distill_text_with_rules, strip_ansi_and_cr};
use crate::jev::{noul_answer, JevAsker, JevClient, JevQuestions, NoulQuestion};

const MAX_SCAN_FILES: usize = 250;
const MAX_SCAN_FILE_BYTES: u64 = 1_500_000;
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "build",
    "dist",
    ".next",
    "__pycache__",
    ".venv",
    "venv",
    ".cache",
];

/// Zero-dependency JSON-RPC 2.0 stdio MCP server exposing Code Mode tools:
/// - `jev_query`: multi-file/log BM25 recall + Jev semantic rerank in 1 call
/// - `code_exec`: run a compact local script (python/node/sh) and return distilled stdout
pub fn run_mcp_server() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_jsonrpc(&req) {
            if let Ok(s) = serde_json::to_string(&resp) {
                let _ = writeln!(out, "{s}");
                let _ = out.flush();
            }
        }
    }
}

pub fn handle_jsonrpc(req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = req.get("id").cloned();

    // JSON-RPC notifications have no id and expect no response
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }

    let id = id.unwrap_or(Value::Null);
    match method {
        "initialize" => {
            let client_proto = req
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": client_proto,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "tokencrunch",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": "crunch_query",
                        "description": "Code-Mode multi-file/log search: runs fast local BM25 recall across files or a directory (~5ms) then semantically reranks top windows with Jev (~200ms), returning only verbatim relevant lines with file:L<start>-L<end> coordinates in 1 turn instead of many read_file calls.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "question": {
                                    "type": "string",
                                    "description": "What you want to find or verify across the files/logs."
                                },
                                "paths": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "Explicit file paths to search (optional if `dir` is provided)."
                                },
                                "dir": {
                                    "type": "string",
                                    "description": "Directory to walk recursively (skips .git, target, node_modules, build)."
                                },
                                "ext": {
                                    "type": "string",
                                    "description": "Optional comma-separated file extensions filter, e.g. 'rs,ts,cpp,h,md'."
                                },
                                "top_k": {
                                    "type": "integer",
                                    "description": "Maximum verbatim windows to return (default 5)."
                                },
                                "use_jev": {
                                    "type": "boolean",
                                    "description": "Use Jev semantic reranking over BM25 candidates (default true; auto-falls back to BM25 if offline)."
                                }
                            },
                            "required": ["question"]
                        }
                    },
                    {
                        "name": "code_exec",
                        "description": "Code-Mode programmatic execution: run a short local script (python, node, or sh) to inspect, filter, diff, or aggregate across many files/outputs in one turn. Intermediate data stays in script memory; stdout >= 6KB is automatically distilled with a verbatim spill log.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "code": {
                                    "type": "string",
                                    "description": "Script source to execute."
                                },
                                "lang": {
                                    "type": "string",
                                    "enum": ["python", "node", "sh"],
                                    "description": "Interpreter (default: python)."
                                },
                                "cwd": {
                                    "type": "string",
                                    "description": "Optional working directory."
                                },
                                "timeout_secs": {
                                    "type": "integer",
                                    "description": "Timeout in seconds (default 20, max 60)."
                                }
                            },
                            "required": ["code"]
                        }
                    }
                ]
            }
        })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let res = match name {
                "crunch_query" | "jev_query" => tool_jev_query(&args),
                "code_exec" => tool_code_exec(&args),
                _ => Err(format!("unknown tool: {name}")),
            };
            match res {
                Ok(text) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }]
                    }
                })),
                Err(msg) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }]
                    }
                })),
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        })),
    }
}

fn tool_jev_query(args: &Value) -> Result<String, String> {
    let question = args
        .get("question")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`question` is required".to_string())?;
    let top_k = args
        .get("top_k")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 15))
        .unwrap_or(5);
    let use_jev = args
        .get("use_jev")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let exts: Vec<String> = args
        .get("ext")
        .and_then(|v| v.as_str())
        .map(|s| {
            s.split(',')
                .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
        for p in arr {
            if let Some(s) = p.as_str() {
                let pb = PathBuf::from(s);
                if pb.is_file() {
                    files.push(pb);
                }
            }
        }
    }
    if let Some(dir_s) = args.get("dir").and_then(|v| v.as_str()) {
        let dir = PathBuf::from(dir_s);
        if dir.is_dir() {
            collect_files(&dir, &exts, &mut files);
        }
    }
    if files.is_empty() {
        return Err("no readable files found (pass `paths` and/or `dir`)".to_string());
    }

    let cfg = Config::load(
        args.get("dir")
            .and_then(|v| v.as_str())
            .map(Path::new),
    );
    let client = if use_jev {
        cfg.api_key
            .as_ref()
            .map(|k| JevClient::new(k.clone(), Some(cfg.model.clone()), Some(cfg.base_url.clone())))
    } else {
        None
    };
    let asker: Option<&dyn JevAsker> = client.as_ref().map(|c| c as &dyn JevAsker);

    multi_file_query(&files, question, top_k, asker, cfg.keep_threshold)
}

pub fn multi_file_query(
    files: &[PathBuf],
    question: &str,
    top_k: usize,
    jev_asker: Option<&dyn JevAsker>,
    keep_threshold: f64,
) -> Result<String, String> {
    let started = Instant::now();
    let q_lower = question.to_ascii_lowercase();
    let q_terms = tokenize_query(&q_lower);
    if q_terms.is_empty() {
        return Err("question has no searchable terms".to_string());
    }
    let n_terms = q_terms.len();

    struct WindowHit {
        file: PathBuf,
        start_line: usize,
        end_line: usize,
        text: String,
        tf: Vec<u16>,
        len: usize,
        has_exact: bool,
    }

    let mut all_windows: Vec<WindowHit> = Vec::new();
    let mut total_windows = 0usize;
    let mut total_len = 0usize;
    let mut df = vec![0usize; n_terms];
    let mut scanned_files = 0usize;

    const WIN: usize = 20;
    const STRIDE: usize = 10;

    for path in files.iter().take(MAX_SCAN_FILES) {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SCAN_FILE_BYTES {
            continue;
        }
        let Ok(raw_bytes) = fs::read(path) else {
            continue;
        };
        if raw_bytes[..raw_bytes.len().min(2048)].contains(&0) {
            continue;
        }
        scanned_files += 1;
        let text = String::from_utf8_lossy(&raw_bytes);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            continue;
        }

        let mut start = 0usize;
        while start < lines.len() {
            let end = (start + WIN).min(lines.len());
            total_windows += 1;
            let mut w_len = 0usize;
            let mut tf = vec![0u16; n_terms];
            let mut any_hit = false;
            let mut has_exact = false;

            for &l in &lines[start..end] {
                w_len += l.split_whitespace().count().max(1);
                let low = l.to_ascii_lowercase();
                if low.contains(&q_lower) {
                    has_exact = true;
                }
                for (ti, qt) in q_terms.iter().enumerate() {
                    if low.contains(qt.as_str()) {
                        let c = low.matches(qt.as_str()).count().min(u16::MAX as usize) as u16;
                        tf[ti] = tf[ti].saturating_add(c);
                        any_hit = true;
                    }
                }
            }
            total_len += w_len;

            if any_hit {
                for ti in 0..n_terms {
                    if tf[ti] > 0 {
                        df[ti] += 1;
                    }
                }
                let snippet = lines[start..end]
                    .iter()
                    .map(|l| strip_ansi_and_cr(l).into_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
                all_windows.push(WindowHit {
                    file: path.clone(),
                    start_line: start + 1,
                    end_line: end,
                    text: snippet,
                    tf,
                    len: w_len,
                    has_exact,
                });
            }

            if end == lines.len() {
                break;
            }
            start += STRIDE;
        }
    }

    if all_windows.is_empty() {
        return Ok(format!(
            "No matches for \"{question}\" across {scanned_files} file(s) ({}ms).\n",
            started.elapsed().as_millis()
        ));
    }

    let n_docs = (total_windows as f64).max(1.0);
    let avg_dl = (total_len as f64 / n_docs).max(1.0);
    let k1 = 1.5_f64;
    let b = 0.75_f64;

    let mut scored: Vec<(usize, f64)> = all_windows
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let mut score = 0.0_f64;
            for ti in 0..n_terms {
                let tf = w.tf[ti] as f64;
                if tf == 0.0 {
                    continue;
                }
                let doc_freq = df[ti] as f64;
                let idf = ((n_docs - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let denom = tf + k1 * (1.0 - b + b * (w.len as f64 / avg_dl));
                score += idf * (tf * (k1 + 1.0)) / denom;
            }
            if w.has_exact {
                score += 4.0;
            }
            (i, score)
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let use_local_onnx = jev_asker.is_none() && crate::rerank::is_available();
    let recall_k = if jev_asker.is_some() || use_local_onnx {
        top_k.max(20)
    } else {
        top_k
    };
    let mut recalled: Vec<(usize, f64)> = Vec::new();
    for (idx, score) in scored {
        let w = &all_windows[idx];
        let overlaps = recalled.iter().any(|&(pi, _)| {
            let pw = &all_windows[pi];
            w.file == pw.file && w.start_line <= pw.end_line && pw.start_line <= w.end_line
        });
        if !overlaps {
            recalled.push((idx, score));
            if recalled.len() >= recall_k {
                break;
            }
        }
    }

    let mut final_picks: Vec<(usize, f64, Option<f64>)> = Vec::new();
    let mut rerank_label = "BM25";
    if let Some(asker) = jev_asker {
        rerank_label = "BM25+Jev";
        let mut snippets = Vec::with_capacity(recalled.len());
        let mut questions: JevQuestions = BTreeMap::new();
        for (rank, &(idx, bm25)) in recalled.iter().enumerate() {
            let w = &all_windows[idx];
            let wid = format!("w{}", rank + 1);
            let clipped: String = w.text.chars().take(1000).collect();
            snippets.push(json!({
                "id": wid,
                "location": format!("{}:L{}-L{}", w.file.display(), w.start_line, w.end_line),
                "bm25": (bm25 * 100.0).round() / 100.0,
                "text": clipped,
            }));
            questions.insert(
                wid.clone(),
                NoulQuestion::new(format!(
                    "Code/log snippet {wid} ({}:L{}-L{}) directly answers or provides key evidence for the question",
                    w.file.display(),
                    w.start_line,
                    w.end_line
                )),
            );
        }
        let state = json!({
            "context": "Select only the verbatim code or log snippets that directly answer the developer's question.",
            "question": question,
            "snippets": snippets,
        });
        if let Ok(resp) = asker.ask(&state, &questions) {
            let mut reranked: Vec<(usize, f64, f64)> = recalled
                .iter()
                .enumerate()
                .filter_map(|(rank, &(idx, bm25))| {
                    let p = noul_answer(&resp.answers, &format!("w{}", rank + 1)).ok()?;
                    Some((idx, bm25, p))
                })
                .collect();
            reranked.sort_by(|a, b| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (idx, bm25, p) in reranked {
                if p >= keep_threshold || final_picks.is_empty() {
                    final_picks.push((idx, bm25, Some(p)));
                    if final_picks.len() >= top_k {
                        break;
                    }
                }
            }
        }
    } else if use_local_onnx && recalled.len() > 1 {
        let docs: Vec<String> = recalled
            .iter()
            .map(|&(idx, _)| {
                let w = &all_windows[idx];
                format!(
                    "{}:L{}-L{}\n{}",
                    w.file.display(),
                    w.start_line,
                    w.end_line,
                    w.text.chars().take(900).collect::<String>()
                )
            })
            .collect();
        if let Some(probs) = crate::rerank::score_docs_if_available(question, &docs) {
            rerank_label = "BM25+Ettin17M";
            let mut reranked: Vec<(usize, f64, f64)> = recalled
                .iter()
                .zip(probs)
                .map(|(&(idx, bm25), p)| (idx, bm25, p))
                .collect();
            reranked.sort_by(|a, b| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (idx, bm25, p) in reranked.into_iter().take(top_k) {
                final_picks.push((idx, bm25, Some(p)));
            }
        }
    }

    if final_picks.is_empty() {
        rerank_label = "BM25";
        for (idx, bm25) in recalled.into_iter().take(top_k) {
            final_picks.push((idx, bm25, None));
        }
    }

    let mode = rerank_label;
    let score_tag = if rerank_label == "BM25+Ettin17M" { "ettin" } else { "jev" };
    let mut out = format!(
        "crunch_query [{mode}] · scanned {scanned_files} file(s) in {}ms · returning {} verbatim match(es):\n",
        started.elapsed().as_millis(),
        final_picks.len()
    );
    for (idx, bm25, jev_p) in final_picks {
        let w = &all_windows[idx];
        match jev_p {
            Some(p) => out.push_str(&format!(
                "\n── {}:L{}-L{} ({score_tag}={:.2}, bm25={:.2}) ──\n",
                w.file.display(),
                w.start_line,
                w.end_line,
                p,
                bm25
            )),
            None => out.push_str(&format!(
                "\n── {}:L{}-L{} (bm25={:.2}) ──\n",
                w.file.display(),
                w.start_line,
                w.end_line,
                bm25
            )),
        }
        for (off, line) in w.text.lines().enumerate() {
            out.push_str(&format!("{:>5}: {line}\n", w.start_line + off));
        }
    }
    Ok(out)
}

fn tool_code_exec(args: &Value) -> Result<String, String> {
    let code = args
        .get("code")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "`code` is required".to_string())?;
    let lang = args
        .get("lang")
        .and_then(|v| v.as_str())
        .unwrap_or("python");
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 60);
    let cwd = args.get("cwd").and_then(|v| v.as_str()).map(PathBuf::from);

    let (bin, flag): (String, &str) = match lang {
        "python" | "python3" => {
            if cfg!(windows) {
                ("python".to_string(), "-c")
            } else {
                ("python3".to_string(), "-c")
            }
        }
        "node" | "js" | "javascript" => ("node".to_string(), "-e"),
        "sh" | "zsh" | "bash" => (crate::distill::resolve_shell(), "-c"),
        other => return Err(format!("unsupported lang: {other}")),
    };

    let mut cmd = Command::new(&bin);
    cmd.arg(flag)
        .arg(code)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(ref dir) = cwd {
        cmd.current_dir(dir);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {bin}: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let t_out = stdout_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = p.read_to_end(&mut v);
            v
        })
    });
    let t_err = stderr_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = p.read_to_end(&mut v);
            v
        })
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("code_exec timed out after {timeout_secs}s"));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("wait error: {e}")),
        }
    };

    let out_bytes = t_out.and_then(|h| h.join().ok()).unwrap_or_default();
    let err_bytes = t_err.and_then(|h| h.join().ok()).unwrap_or_default();
    let mut combined = Vec::with_capacity(out_bytes.len() + err_bytes.len() + 16);
    combined.extend_from_slice(&out_bytes);
    if !err_bytes.is_empty() {
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        combined.extend_from_slice(b"--- stderr ---\n");
        combined.extend_from_slice(&err_bytes);
    }

    let exit_code = status.code().unwrap_or(1);
    let text = String::from_utf8_lossy(&combined);
    let body = if combined.len() >= 6144 {
        let spill = plugin_data_dir()
            .join("code-exec-logs")
            .join(format!("exec-{}.log", crate::metrics::now_unix()));
        if let Some(parent) = spill.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&spill, &combined);
        let cfg = Config::load(cwd.as_deref());
        distill_text_with_rules(
            &text,
            Some(&spill.display().to_string()),
            None,
            &cfg.extra_error_patterns,
            &cfg.extra_noise_patterns,
        )
    } else {
        text.into_owned()
    };

    if exit_code == 0 {
        Ok(body)
    } else {
        Err(format!("exit code {exit_code}\n{body}"))
    }
}

fn collect_files(dir: &Path, exts: &[String], out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();
    for path in sorted {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        if path.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if SKIP_DIRS.contains(&name) || name.starts_with('.') {
                continue;
            }
            collect_files(&path, exts, out);
        } else if path.is_file() {
            if !exts.is_empty() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if !exts.contains(&ext) {
                    continue;
                }
            }
            out.push(path);
        }
    }
}

fn tokenize_query(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "where", "what", "how", "does",
        "into", "are", "was", "were", "have", "has", "about", "which", "when", "find",
    ];
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_list_and_code_exec() {
        let init = handle_jsonrpc(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "tokencrunch");

        let list = handle_jsonrpc(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);

        let exec = handle_jsonrpc(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "code_exec",
                "arguments": { "lang": "python", "code": "print(sum(range(10)))" }
            }
        }))
        .unwrap();
        assert_eq!(exec["result"]["content"][0]["text"].as_str().unwrap().trim(), "45");
    }

    #[test]
    fn mcp_jev_query_scans_directory_without_jev() {
        let dir = std::env::temp_dir().join(format!("agy_jev_mcp_q_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("a.rs"), "pub fn unrelated() { println!(\"hi\"); }\n").unwrap();
        fs::write(
            dir.join("b.rs"),
            "pub fn vorticity_confinement_step(dt: f32) -> f32 {\n    dt * 0.5\n}\n",
        )
        .unwrap();

        let out = multi_file_query(
            &[dir.join("a.rs"), dir.join("b.rs")],
            "where is vorticity_confinement_step defined?",
            2,
            None,
            0.5,
        )
        .unwrap();
        assert!(out.contains("b.rs:L1-L3"));
        assert!(out.contains("vorticity_confinement_step"));
        let _ = fs::remove_dir_all(&dir);
    }
}
