# Local Ettin-17M ONNX Reranker, 128B Scorer & Open Decision Models

`agy-jev-compact` avoids paying remote API latency or cost on obvious decisions by offering a **3-tier decision ladder** — from a 128-byte in-binary linear model up to a 17M-parameter ModernBERT cross-encoder running in-process via static ONNX Runtime, and optional self-hosted open Jev-style servers or TypeSafe Jev cloud.

## The 3-tier decision ladder

| Tier | Model | Footprint | Speed (M4 Max) | Best for |
| --- | --- | --- | --- | --- |
| **Tier 0 — Structural** | Built-in 128B logistic model (16 features) | 128 bytes | `< 0.1 ms` | Zero-download baseline, hard structural guards (`unresolved_error`, `superseded_read`) |
| **Tier 1 — In-Process Semantic** | **`cross-encoder/ettin-reranker-17m-v1`** (INT8 ONNX, Apache-2.0) | ~21 MB cached (`model pull`), zero server | **6 ms / 4 pairs**, **~1.26 s / 131 calls** | Default **100% offline** compaction (**94.5% agreement with Jev, 0 false drops, 77% char reduction**), offline `read_file` narrowing, offline `find`, offline `jev_query` |
| **Tier 2 — Remote / Self-Hosted** | **TypeSafe Jev** (`jev-latest`) or self-hosted open decision server via `baseUrl` | External API or local GPU server | ~300–400 ms / session | Highest precision on nuanced multi-step agent state (`hybrid` or `jev` mode) |

## Tier 1: `cross-encoder/ettin-reranker-17m-v1` (INT8 ONNX)

`ettin-reranker-17m-v1` is a 17M-parameter **ModernBERT** cross-encoder distilled from `mixedbread-ai/mxbai-rerank-large-v2` (1.5B) under Apache-2.0. Unlike legacy 2019 BERT/TinyBERT models, ModernBERT was trained on code + technical text with a modern BPE tokenizer and long context.

### Setup & Benchmarking
```bash
agy-jev-compact model pull                      # downloads ~21 MB (arch-specific INT8 ONNX + tokenizer + 265 KB head)
agy-jev-compact model status                    # inspect cache path, variant (arm64 vs avx2), and size
agy-jev-compact model bench                     # 4-pair sanity check (~6 ms)
agy-jev-compact model bench <conv-id|path>      # head-to-head comparison vs Jev on a real session
agy-jev-compact model remove                    # delete cached weights
```

### How Ettin-17M integrates everywhere
- **Compaction (`--scorer local` / `hybrid`):** Scores `(goal, tool_call)` in mini-batches and fuses semantic probability with structural safety rules (never drops unresolved compiler/test errors; aggressively damps superseded reads and resolved errors).
- **Move 2 `read_file` narrowing:** When the `<1 ms` exact-symbol fast path misses and no Jev key is set, scores file block outlines locally with Ettin-17M.
- **`find` & Code Mode `jev_query`:** When offline (`--no-jev` or no API key), automatically reranks top BM25 windows with Ettin-17M (`[BM25+Ettin17M]`, e.g. `245 ms` across 14 Rust files).
- **Minimal binary option:** Build without ONNX Runtime via `cargo build --release --no-default-features` (~2.5 MB binary, falls back to 128B + Jev).

## Tier 2: Self-Hosted Open Jev-Style Models (`baseUrl`)

If you have a local GPU or Apple Silicon box with headroom and want a heavier open-weights decision model (calibrated yes/no probabilities against a natural-language rule, closer to Jev's full interface), `agy-jev-compact` supports any Jev-compatible HTTP endpoint via `"baseUrl"` in `~/.gemini/config/agy-jev-compact.json` (or `AGY_JEV_BASE_URL`):

- **Laya (322M–421M, Apache-2.0):** Compact open Jev-style decision model supporting yes/no probability, Choice, and Score queries (`pip install laya`).
- **IVE-4B & Ivonnet-0.8B (Apache-2.0):** Open-weights Jev-style decision and reranking models with inference server.
- **Qwen3-Reranker (0.6B / 4B / 8B, Apache-2.0):** Strong open reranker family if you wrap it behind a Jev-compatible `/v1/systemone` adapter.

## Tier 0: 128B Structural Scorer & `xray --retune`

The 16 structural features (`recency`, `is_error`, `is_unresolved_error`, `is_resolved_error`, `is_superseded_read`, tool type, `path_active`, `goal_input_overlap`, `goal_result_overlap`, `log_result_size`, `already_distilled`, `is_early_anchor`) always run alongside Ettin-17M or standalone when no ONNX model is pulled.

```bash
# Audit Local vs Jev disagreements (false drops shown first) and retune 128B weights
agy-jev-compact xray <conv-id|transcript.jsonl> --retune
agy-jev-compact xray --retune --all --sessions 8

# Standalone retrain or reset to built-in 128B defaults
agy-jev-compact train
agy-jev-compact train --reset
```

### Safety rails on `train`
1. **Class-balance guard:** Requires `>= 10` kept (`>= 0.5`) AND `>= 10` dropped (`< 0.5`) examples for both `keepCall` and `keepResult` before overwriting weights (override with `--force`).
2. **2.5× asymmetric false-drop loss + held-out gate:** Dropping a call Jev kept is penalized 2.5× harder than keeping an extra call; weights save to `~/.gemini/config/agy-jev-compact-weights.json` only if chronological 80/20 held-out Brier improves without regressing false-drop rate.
