# 128B Local Scorer, Hybrid Cascade & `xray --retune`

Calling a remote model on every single tool call during compaction adds latency and API spend — even for obvious calls like a superseded `read_file` from 200 turns ago or an active unresolved compiler error from 2 turns ago.

`agy-jev-compact` includes a **128-byte (32 × `f32`) logistic scorer** baked directly into the Rust binary. It runs in **`< 0.05 ms` per call** with zero allocations, zero ML runtime, and zero network calls.

## The 16 engineered features

Two linear heads (`w_call` for keeping the call, `w_result` for keeping its verbatim output) score every tool call on 16 signals extracted in a single linear pass:

| # | Feature | Signal |
| --- | --- | --- |
| 0 | `bias` | Base keep/drop prior |
| 1 | `recency` | Normalized position in conversation (`0.0` oldest → `1.0` newest) |
| 2 | `is_error` | Tool call returned an error |
| 3 | `is_unresolved_error` | Command error with no later passing command |
| 4 | `is_resolved_error` | Command error superseded by a later passing command |
| 5 | `is_superseded_read` | File was read or edited again later in the session |
| 6–9 | `is_mutating/read/cmd/search_tool` | Tool category indicators |
| 10 | `path_active` | File path appears in recent messages or active goal |
| 11–12 | `goal_input_overlap`, `goal_result_overlap` | Keyword overlap with the user's active goal |
| 13 | `log_result_size` | `ln(result_chars + 1) / 12` (penalizes stale giant dumps) |
| 14 | `already_distilled` | Output was already distilled by Move 1 |
| 15 | `is_early_anchor` | Early non-superseded context in the first 15% of the session |

## Three scoring modes (`--scorer` / `scorerMode`)

| Mode | Behavior | Speed & cost |
| --- | --- | --- |
| `hybrid` *(default)* | Confident local predictions (`p <= 0.25` drop or `p >= 0.75` keep) stay local (`0 ms`, `$0`); only ambiguous calls (`0.25 < p < 0.75`) are batched to Jev. | Cuts Jev API calls **~38–80%** while preserving Jev accuracy on edge cases |
| `local` | 100% offline using built-in or retuned 128B weights. | **~33 ms** on 300+ calls, **$0**, no API key needed |
| `jev` | Sends all unpinned calls to TypeSafe Jev (`jev-latest`). | Maximum semantic precision; logs distillation samples for `train` |

## Auditing & retuning with `xray --retune`

During any `hybrid` or `jev` pass, `agy-jev-compact` logs **numeric-only** `(features, jev_call, jev_result)` pairs (zero raw code or prompt text) to its local distill log. You don't have to wait passively for compactions — `xray --retune` audits your real sessions and retunes the local weights on demand:

```bash
# Audit one session (shows bloat + Local vs Jev false drops/keeps) and retune
agy-jev-compact xray <conv-id|transcript.jsonl> --retune

# Harvest recent Antigravity, Claude Code, Codex, and Pi transcripts & retune right now
agy-jev-compact xray --retune --all --sessions 8

# Standalone retrain from accumulated samples, or reset back to built-in 128B defaults
agy-jev-compact train
agy-jev-compact train --reset
```

## Two safety rails against bad weights

1. **Class-balance guard:** Automatic saving requires at least **10 kept (`>= 0.5`) AND 10 dropped (`< 0.5`)** examples for both `keepCall` and `keepResult`. A single all-drop session can never collapse the model into "drop everything" (override explicitly with `--force`).
2. **Asymmetric false-drop loss (2.5×) + held-out gate:** Dropping a call Jev wanted to keep is penalized **2.5×** harder than keeping an extra call Jev dropped. Weights are written to `~/.gemini/config/agy-jev-compact-weights.json` **only** when held-out (chronological 80/20 split) Brier score improves without regressing false-drop rate.
