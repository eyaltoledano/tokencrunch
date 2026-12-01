use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(feature = "local-onnx")]
use std::time::Instant;

use crate::config::plugin_data_dir;

pub const MODEL_REPO: &str = "cross-encoder/ettin-reranker-17m-v1";
pub const MODEL_DIR_NAME: &str = "ettin-reranker-17m-v1";
#[allow(dead_code)]
const HIDDEN_DIM: usize = 256;
#[allow(dead_code)]
const MAX_SEQ_LEN: usize = 512;
#[allow(dead_code)]
const BATCH_SIZE: usize = 16;

#[derive(Debug, Clone)]
pub struct ModelFileSpec {
    pub remote_path: &'static str,
    pub local_name: &'static str,
}

pub fn onnx_remote_path() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "onnx/model_qint8_arm64.onnx"
    } else {
        "onnx/model_quint8_avx2.onnx"
    }
}

pub fn model_files() -> Vec<ModelFileSpec> {
    vec![
        ModelFileSpec {
            remote_path: onnx_remote_path(),
            local_name: "model.onnx",
        },
        ModelFileSpec {
            remote_path: "tokenizer.json",
            local_name: "tokenizer.json",
        },
        ModelFileSpec {
            remote_path: "2_Dense/model.safetensors",
            local_name: "head_dense1.safetensors",
        },
        ModelFileSpec {
            remote_path: "3_LayerNorm/model.safetensors",
            local_name: "head_norm.safetensors",
        },
        ModelFileSpec {
            remote_path: "4_Dense/model.safetensors",
            local_name: "head_dense2.safetensors",
        },
    ]
}

pub fn model_dir() -> PathBuf {
    plugin_data_dir().join("models").join(MODEL_DIR_NAME)
}

#[derive(Debug, Clone)]
pub struct ModelStatus {
    pub compiled_in: bool,
    pub installed: bool,
    pub repo: String,
    pub onnx_variant: String,
    pub dir: PathBuf,
    pub total_bytes: u64,
    pub missing_files: Vec<String>,
}

pub fn status() -> ModelStatus {
    let dir = model_dir();
    let mut total_bytes = 0u64;
    let mut missing = Vec::new();
    for spec in model_files() {
        let p = dir.join(spec.local_name);
        match fs::metadata(&p) {
            Ok(m) if m.is_file() && m.len() > 0 => total_bytes += m.len(),
            _ => missing.push(spec.local_name.to_string()),
        }
    }
    ModelStatus {
        compiled_in: cfg!(feature = "local-onnx"),
        installed: missing.is_empty(),
        repo: MODEL_REPO.to_string(),
        onnx_variant: onnx_remote_path().to_string(),
        dir,
        total_bytes,
        missing_files: missing,
    }
}

pub fn is_available() -> bool {
    !cfg!(test) && cfg!(feature = "local-onnx") && status().installed
}

/// Convenience helper: if the local Ettin-17M INT8 ONNX model is installed, loads it and
/// scores `(query, docs)` in one batched pass. Returns `None` if unavailable or on error.
pub fn score_docs_if_available(query: &str, docs: &[String]) -> Option<Vec<f64>> {
    if docs.is_empty() || !is_available() {
        return None;
    }
    let mut rr = LocalReranker::load().ok()?;
    rr.score_pairs(query, docs).ok()
}

/// Fuses Ettin-17M semantic cross-encoder probability `p_sem` with calibrated structural
/// adjustments from the 16-feature vector (`x`), preserving 0-false-drop safety on active
/// unresolved errors while dropping stale superseded/irrelevant calls cleanly.
pub fn fuse_semantic_and_structural(
    p_sem: f64,
    x: &[f32; crate::scorer::NUM_FEATURES],
    _base: (f64, f64),
) -> (f64, f64) {
    let recency = x[1] as f64;
    let is_unresolved_err = x[3] > 0.5;
    let is_resolved_err = x[4] > 0.5;
    let is_superseded_read = x[5] > 0.5;
    let path_active = x[10] as f64;
    let log_size = x[13] as f64;

    if is_unresolved_err {
        return (p_sem.max(0.88), p_sem.max(0.85));
    }
    if is_resolved_err {
        return ((p_sem * 0.30).clamp(0.0, 1.0), (p_sem * 0.15).clamp(0.0, 1.0));
    }
    if is_superseded_read {
        return ((p_sem * 0.35).clamp(0.0, 1.0), (p_sem * 0.15).clamp(0.0, 1.0));
    }

    let recency_adj = 0.08 * (recency - 0.5);
    let active_adj = 0.05 * path_active;
    let kc = (p_sem + recency_adj + active_adj).clamp(0.0, 1.0);
    let kr = (p_sem * 0.90 + recency_adj + active_adj - 0.10 * log_size).clamp(0.0, 1.0);
    (kc, kr)
}

/// Downloads all 5 files for `cross-encoder/ettin-reranker-17m-v1` (~21 MB total)
/// atomically into the local cache directory.
pub fn pull_model(progress: bool) -> Result<ModelStatus, String> {
    let dir = model_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .build();

    for spec in model_files() {
        let dst = dir.join(spec.local_name);
        if fs::metadata(&dst).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
            if progress {
                eprintln!("  cached   {}", spec.local_name);
            }
            continue;
        }
        let url = format!("https://huggingface.co/{MODEL_REPO}/resolve/main/{}", spec.remote_path);
        if progress {
            eprintln!("  fetching {} ...", spec.remote_path);
        }
        let resp = agent
            .get(&url)
            .set("User-Agent", "agy-jev-compact")
            .call()
            .map_err(|e| format!("download {url}: {e}"))?;

        let tmp = dir.join(format!("{}.tmp.{}", spec.local_name, std::process::id()));
        let mut reader = resp.into_reader();
        let mut out = fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        let n = std::io::copy(&mut reader, &mut out)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        out.flush().map_err(|e| format!("flush {}: {e}", tmp.display()))?;
        drop(out);
        if n == 0 {
            let _ = fs::remove_file(&tmp);
            return Err(format!("empty response downloading {url}"));
        }
        fs::rename(&tmp, &dst).map_err(|e| format!("rename {}: {e}", dst.display()))?;
        if progress {
            eprintln!("  saved    {} ({:.2} MB)", spec.local_name, n as f64 / 1e6);
        }
    }

    Ok(status())
}

pub fn remove_model() -> Result<bool, String> {
    let dir = model_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Minimal zero-dependency safetensors F32 reader for the 265 KB Ettin classification head.
#[allow(dead_code)]
fn load_safetensors_f32(path: &Path) -> Result<HashMap<String, Vec<f32>>, String> {
    let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if raw.len() < 8 {
        return Err(format!("truncated safetensors header in {}", path.display()));
    }
    let header_len = u64::from_le_bytes(raw[0..8].try_into().unwrap()) as usize;
    let data_start = 8 + header_len;
    if data_start > raw.len() {
        return Err(format!("invalid safetensors header_len in {}", path.display()));
    }
    let header: serde_json::Value = serde_json::from_slice(&raw[8..data_start])
        .map_err(|e| format!("parse safetensors header in {}: {e}", path.display()))?;
    let obj = header
        .as_object()
        .ok_or_else(|| format!("safetensors header is not an object in {}", path.display()))?;

    let mut tensors = HashMap::new();
    for (name, meta) in obj {
        if name == "__metadata__" {
            continue;
        }
        let dtype = meta.get("dtype").and_then(|v| v.as_str()).unwrap_or("");
        if dtype != "F32" {
            return Err(format!("unsupported dtype {dtype} for tensor {name}"));
        }
        let offsets = meta
            .get("data_offsets")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("missing data_offsets for {name}"))?;
        if offsets.len() != 2 {
            return Err(format!("bad data_offsets for {name}"));
        }
        let s = offsets[0].as_u64().unwrap_or(0) as usize;
        let e = offsets[1].as_u64().unwrap_or(0) as usize;
        if data_start + e > raw.len() || e < s || (e - s) % 4 != 0 {
            return Err(format!("invalid byte range [{s}, {e}) for {name}"));
        }
        let slice = &raw[data_start + s..data_start + e];
        let mut vals = Vec::with_capacity((e - s) / 4);
        for chunk in slice.chunks_exact(4) {
            vals.push(f32::from_le_bytes(chunk.try_into().unwrap()));
        }
        tensors.insert(name.clone(), vals);
    }
    Ok(tensors)
}

/// Exact SentenceTransformers v5 classification head for `cross-encoder/ettin-reranker-17m-v1`:
/// CLS pool (256) -> Dense1 (256x256, GELU) -> LayerNorm (256) -> Dense2 (256->1 + bias) -> sigmoid.
#[allow(dead_code)]
pub struct ClassifierHead {
    w1: Vec<f32>, // [256 * 256] row-major
    norm_w: Vec<f32>,
    norm_b: Vec<f32>,
    w2: Vec<f32>,
    b2: f32,
}

#[allow(dead_code)]
impl ClassifierHead {
    pub fn load_from_dir(dir: &Path) -> Result<Self, String> {
        let mut d1 = load_safetensors_f32(&dir.join("head_dense1.safetensors"))?;
        let mut ln = load_safetensors_f32(&dir.join("head_norm.safetensors"))?;
        let mut d2 = load_safetensors_f32(&dir.join("head_dense2.safetensors"))?;

        let w1 = d1
            .remove("linear.weight")
            .ok_or_else(|| "missing linear.weight in head_dense1".to_string())?;
        let norm_w = ln
            .remove("norm.weight")
            .ok_or_else(|| "missing norm.weight in head_norm".to_string())?;
        let norm_b = ln
            .remove("norm.bias")
            .ok_or_else(|| "missing norm.bias in head_norm".to_string())?;
        let w2 = d2
            .remove("linear.weight")
            .ok_or_else(|| "missing linear.weight in head_dense2".to_string())?;
        let b2_vec = d2
            .remove("linear.bias")
            .ok_or_else(|| "missing linear.bias in head_dense2".to_string())?;

        if w1.len() != HIDDEN_DIM * HIDDEN_DIM
            || norm_w.len() != HIDDEN_DIM
            || norm_b.len() != HIDDEN_DIM
            || w2.len() != HIDDEN_DIM
            || b2_vec.is_empty()
        {
            return Err("unexpected classifier head tensor shapes".to_string());
        }

        Ok(Self {
            w1,
            norm_w,
            norm_b,
            w2,
            b2: b2_vec[0],
        })
    }

    /// Calibrates raw Ettin-17M MSE teacher-scale score (~0..14) to probability `[0, 1]`.
    pub fn calibrate_score(raw: f64) -> f64 {
        // Distilled via MSELoss from mxbai-rerank-large-v2 (irrelevant ~2..7, relevant ~9..13)
        sigmoid((raw - 8.2) / 1.5)
    }

    pub fn score_cls(&self, h: &[f32]) -> (f64, f64) {
        let mut y = [0.0_f32; HIDDEN_DIM];
        for (o, yo) in y.iter_mut().enumerate() {
            let row = &self.w1[o * HIDDEN_DIM..(o + 1) * HIDDEN_DIM];
            let mut acc = 0.0_f32;
            for i in 0..HIDDEN_DIM {
                acc += row[i] * h[i];
            }
            *yo = gelu_exact(acc);
        }

        // LayerNorm (eps = 1e-5)
        let mut mean = 0.0_f64;
        for &v in &y {
            mean += v as f64;
        }
        mean /= HIDDEN_DIM as f64;
        let mut var = 0.0_f64;
        for &v in &y {
            let d = v as f64 - mean;
            var += d * d;
        }
        var /= HIDDEN_DIM as f64;
        let inv_std = 1.0 / (var + 1e-5).sqrt();

        let mut raw = self.b2 as f64;
        for i in 0..HIDDEN_DIM {
            let norm = ((y[i] as f64 - mean) * inv_std) * (self.norm_w[i] as f64)
                + (self.norm_b[i] as f64);
            raw += norm * (self.w2[i] as f64);
        }
        let prob = Self::calibrate_score(raw);
        (raw, prob)
    }
}

#[allow(dead_code)]
#[inline]
fn gelu_exact(x: f32) -> f32 {
    0.5 * x * (1.0 + erf_approx((x as f64) * std::f64::consts::FRAC_1_SQRT_2) as f32)
}

/// Abramowitz & Stegun 7.1.26 error function approximation (max error < 1.5e-7).
#[allow(dead_code)]
#[inline]
fn erf_approx(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let a = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * a);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-a * a).exp();
    sign * y
}

#[allow(dead_code)]
#[inline]
fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z.clamp(-20.0, 20.0)).exp())
}

#[cfg(feature = "local-onnx")]
pub struct LocalReranker {
    session: ort::session::Session,
    tokenizer: tokenizers::Tokenizer,
    head: ClassifierHead,
    pad_id: i64,
}

#[cfg(feature = "local-onnx")]
impl LocalReranker {
    pub fn load() -> Result<Self, String> {
        let dir = model_dir();
        if !status().installed {
            return Err(format!(
                "local model {} not installed (run `agy-jev-compact model pull`)",
                MODEL_REPO
            ));
        }

        let head = ClassifierHead::load_from_dir(&dir)?;

        let mut tokenizer = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| format!("load tokenizer.json: {e}"))?;
        let pad_id = tokenizer.token_to_id("[PAD]").unwrap_or(50283) as i64;
        let _ = tokenizer.with_truncation(Some(tokenizers::TruncationParams {
            max_length: MAX_SEQ_LEN,
            strategy: tokenizers::TruncationStrategy::LongestFirst,
            ..Default::default()
        }));
        tokenizer.with_padding(None);

        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(4);

        let env = ort::init()
            .with_name("agy-jev-compact")
            .build()
            .map_err(|e| format!("ort init: {e}"))?;

        let session = ort::session::Session::builder(&env)
            .map_err(|e| format!("ort builder: {e}"))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| format!("ort opt level: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("ort threads: {e}"))?
            .commit_from_file(dir.join("model.onnx"))
            .map_err(|e| format!("load model.onnx: {e}"))?;

        Ok(Self {
            session,
            tokenizer,
            head,
            pad_id,
        })
    }

    /// Scores `(query, doc)` pairs in mini-batches, returning `(raw_score, calibrated_prob)` pairs.
    pub fn score_pairs_detailed(&mut self, query: &str, docs: &[String]) -> Result<Vec<(f64, f64)>, String> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(docs.len());

        for chunk in docs.chunks(BATCH_SIZE) {
            let mut encodings = Vec::with_capacity(chunk.len());
            let mut max_len = 0usize;
            for doc in chunk {
                let enc = self
                    .tokenizer
                    .encode((query, doc.as_str()), true)
                    .map_err(|e| format!("tokenize: {e}"))?;
                max_len = max_len.max(enc.len());
                encodings.push(enc);
            }
            max_len = max_len.clamp(1, MAX_SEQ_LEN);
            let batch = encodings.len();
            let mut input_ids = vec![self.pad_id; batch * max_len];
            let mut attention_mask = vec![0i64; batch * max_len];

            for (b, enc) in encodings.iter().enumerate() {
                let ids = enc.get_ids();
                let mask = enc.get_attention_mask();
                let len = ids.len().min(max_len);
                let row_off = b * max_len;
                for t in 0..len {
                    input_ids[row_off + t] = ids[t] as i64;
                    attention_mask[row_off + t] = mask[t] as i64;
                }
            }

            let ids_tensor = ort::value::Tensor::from_array(([batch, max_len], input_ids))
                .map_err(|e| format!("ids tensor: {e}"))?;
            let mask_tensor = ort::value::Tensor::from_array(([batch, max_len], attention_mask))
                .map_err(|e| format!("mask tensor: {e}"))?;

            let outputs = self
                .session
                .run(ort::inputs![
                    "input_ids" => ids_tensor,
                    "attention_mask" => mask_tensor,
                ])
                .map_err(|e| format!("ort run: {e}"))?;

            let (shape, data) = outputs["last_hidden_state"]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("extract last_hidden_state: {e}"))?;

            if shape.len() != 3 || shape[2] as usize != HIDDEN_DIM {
                return Err(format!("unexpected last_hidden_state shape: {shape:?}"));
            }
            let seq_stride = (shape[1] as usize) * HIDDEN_DIM;
            for b in 0..batch {
                // Pooling mode is "cls" -> token 0
                let cls_start = b * seq_stride;
                let cls_vec = &data[cls_start..cls_start + HIDDEN_DIM];
                out.push(self.head.score_cls(cls_vec));
            }
        }

        Ok(out)
    }

    /// Scores `(query, doc)` pairs in mini-batches, returning calibrated relevance probabilities
    /// in `[0.0, 1.0]`.
    pub fn score_pairs(&mut self, query: &str, docs: &[String]) -> Result<Vec<f64>, String> {
        Ok(self
            .score_pairs_detailed(query, docs)?
            .into_iter()
            .map(|(_, p)| p)
            .collect())
    }

    pub fn score_pairs_timed(
        &mut self,
        query: &str,
        docs: &[String],
    ) -> Result<(Vec<f64>, u64), String> {
        let t0 = Instant::now();
        let p = self.score_pairs(query, docs)?;
        Ok((p, t0.elapsed().as_millis() as u64))
    }
}

#[cfg(not(feature = "local-onnx"))]
pub struct LocalReranker;

#[cfg(not(feature = "local-onnx"))]
impl LocalReranker {
    pub fn load() -> Result<Self, String> {
        Err("built without `local-onnx` feature".to_string())
    }

    pub fn score_pairs_detailed(
        &mut self,
        _query: &str,
        _docs: &[String],
    ) -> Result<Vec<(f64, f64)>, String> {
        Err("built without `local-onnx` feature".to_string())
    }

    pub fn score_pairs(&mut self, _query: &str, _docs: &[String]) -> Result<Vec<f64>, String> {
        Err("built without `local-onnx` feature".to_string())
    }

    pub fn score_pairs_timed(
        &mut self,
        query: &str,
        docs: &[String],
    ) -> Result<(Vec<f64>, u64), String> {
        self.score_pairs(query, docs).map(|p| (p, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gelu_and_erf_match_pytorch() {
        assert!((erf_approx(0.0)).abs() < 1e-6);
        assert!((erf_approx(1.0) - 0.84270079).abs() < 1e-6);
        assert!((gelu_exact(0.0)).abs() < 1e-6);
        assert!((gelu_exact(1.0) - 0.8413447).abs() < 1e-5);
        assert!((gelu_exact(-1.0) - (-0.15865525)).abs() < 1e-5);
    }

    #[test]
    fn parses_synthetic_safetensors_f32() {
        let tmp = std::env::temp_dir().join(format!("agy_st_test_{}.safetensors", std::process::id()));
        let hdr = r#"{"w":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(hdr.len() as u64).to_le_bytes());
        bytes.extend_from_slice(hdr.as_bytes());
        bytes.extend_from_slice(&1.5_f32.to_le_bytes());
        bytes.extend_from_slice(&(-2.25_f32).to_le_bytes());
        fs::write(&tmp, &bytes).unwrap();

        let parsed = load_safetensors_f32(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert_eq!(parsed["w"], vec![1.5_f32, -2.25_f32]);
    }
}
