/**
 * tokencrunch extension for Pi (pi.dev) & Oh-My-Pi (omp)
 *
 * Zero external package imports so the exact same file works in both Pi and Oh-My-Pi.
 * Uses the local `tokencrunch` Rust binary for:
 *  1. In-place `tool_result` output distillation on bulky bash outputs (>= 4 KB) with verbatim spill logs
 *  2. `tool_call` retry-loop breaker (blocks 3rd identical failing bash call with no edit/write in between)
 *  3. Live `context` pruning before each LLM call (drops stale bulky tool results offline with Ettin-17M once context >= 80k tokens)
 *  4. Native `crunch_query` Code Mode tool (BM25 recall + Ettin-17M/Jev semantic rerank across files/logs in 1 turn)
 *
 * Install (Pi):       cp pi-extension/tokencrunch.ts ~/.pi/agent/extensions/ && /reload
 * Install (Oh-My-Pi): cp pi-extension/tokencrunch.ts ~/.omp/agent/extensions/ && /reload
 * Disable:            PI_TOKENCRUNCH=0 or TOKENCRUNCH_DISABLED=1
 */
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const BIN = process.env.TOKENCRUNCH_BIN ?? "tokencrunch";
const MIN_BYTES = Number(process.env.TOKENCRUNCH_CMD_MIN_BYTES ?? 4096);
const MAX_FAIL_RETRIES = Number(process.env.TOKENCRUNCH_LOOP_GUARD_MAX ?? 2);
const PRUNE_AT_CHARS = Number(process.env.PI_TOKENCRUNCH_PRUNE_AT_TOKENS ?? 80_000) * 4;
const PRUNE_KEEP_RECENT = Number(process.env.PI_TOKENCRUNCH_PRUNE_KEEP_RECENT ?? 8);
const PRUNE_SCORER = process.env.PI_TOKENCRUNCH_PRUNE_SCORER ?? "local";
const SPILL_DIR = join(homedir(), ".pi", "agent", "cache", "tokencrunch", "cmd-logs");

function isEnabled(): boolean {
  if (process.env.PI_TOKENCRUNCH === "0" || process.env.TOKENCRUNCH_DISABLED === "1") {
    return false;
  }
  return true;
}

function normCmd(cmd: string): string {
  return cmd.trim().replace(/\s+/g, " ");
}

export default function (pi: any) {
  if (!isEnabled()) return;

  const pendingBash = new Map<string, string>();
  let lastFailedCmd = "";
  let consecutiveFailures = 0;
  let spillSeq = 0;
  let sessionTokensSaved = 0;

  function updateBadge(ctx: any) {
    if (sessionTokensSaved <= 0) return;
    const label =
      sessionTokensSaved >= 1000
        ? `tc: -${(sessionTokensSaved / 1000).toFixed(1)}k tok`
        : `tc: -${sessionTokensSaved} tok`;
    try {
      ctx?.ui?.setStatus?.("tokencrunch", label);
    } catch {
      // Optional UI hook
    }
  }

  // 1. Retry-loop breaker on identical failing bash calls without edits
  pi.on("tool_call", async (event: any) => {
    if (!isEnabled()) return;
    const name = String(event.toolName ?? "");
    if (name === "edit" || name === "write" || name === "Edit" || name === "Write") {
      lastFailedCmd = "";
      consecutiveFailures = 0;
      return;
    }
    if (name === "bash" || name === "Bash") {
      const rawCmd = String(event.input?.command ?? event.input?.cmd ?? "");
      const norm = normCmd(rawCmd);
      if (norm && norm === lastFailedCmd && consecutiveFailures >= MAX_FAIL_RETRIES) {
        const count = consecutiveFailures;
        consecutiveFailures = 0;
        return {
          block: true,
          reason: `tokencrunch loop guard: \`${norm.slice(0, 120)}\` already failed ${count}x in a row with no file edits. Inspect the error or edit code before retrying.`,
        };
      }
      if (event.toolCallId && norm) {
        pendingBash.set(event.toolCallId, norm);
      }
    }
  });

  // 2. In-place tool_result distillation for bulky bash outputs
  pi.on("tool_result", async (event: any, ctx: any) => {
    if (!isEnabled()) return;
    const name = String(event.toolName ?? "");
    if (name !== "bash" && name !== "Bash") return;

    const norm = event.toolCallId ? pendingBash.get(event.toolCallId) : undefined;
    if (event.toolCallId) pendingBash.delete(event.toolCallId);

    if (norm) {
      if (event.isError) {
        consecutiveFailures = norm === lastFailedCmd ? consecutiveFailures + 1 : 1;
        lastFailedCmd = norm;
      } else {
        lastFailedCmd = "";
        consecutiveFailures = 0;
      }
    }

    const blocks = Array.isArray(event.content) ? event.content : [];
    const text = blocks
      .filter((b: any) => b?.type === "text" && typeof b.text === "string")
      .map((b: any) => b.text)
      .join("\n");

    if (Buffer.byteLength(text, "utf8") < MIN_BYTES) return;

    try {
      mkdirSync(SPILL_DIR, { recursive: true });
      spillSeq += 1;
      const spillPath = join(SPILL_DIR, `pi-${process.pid}-${spillSeq}.log`);
      const res = spawnSync(
        BIN,
        ["distill", "--spill", spillPath, "--min-bytes", String(MIN_BYTES)],
        { input: text, encoding: "utf8", timeout: 5000, maxBuffer: 8 * 1024 * 1024 },
      );
      if (res.status === 0 && res.stdout && res.stdout.length < text.length) {
        sessionTokensSaved += Math.round((text.length - res.stdout.length) / 4);
        updateBadge(ctx);
        return { content: [{ type: "text", text: res.stdout }] };
      }
    } catch {
      // Always fail open
    }
  });

  // 3. Live context pruning before LLM calls once active context grows large
  pi.on("context", async (event: any, ctx: any) => {
    if (!isEnabled()) return;
    if (!Array.isArray(event?.messages) || event.messages.length <= PRUNE_KEEP_RECENT + 2) {
      return;
    }
    const payload = JSON.stringify(event.messages);
    if (payload.length < PRUNE_AT_CHARS) return;

    try {
      const res = spawnSync(
        BIN,
        [
          "prune-context",
          "--scorer",
          PRUNE_SCORER,
          "--keep-recent",
          String(PRUNE_KEEP_RECENT),
        ],
        { input: payload, encoding: "utf8", timeout: 8000, maxBuffer: 32 * 1024 * 1024 },
      );
      if (res.status === 0 && res.stdout) {
        const parsed = JSON.parse(res.stdout);
        if (parsed?.pruned && Array.isArray(parsed.messages)) {
          const savedChars = Math.max(0, (parsed.chars_before ?? 0) - (parsed.chars_after ?? 0));
          sessionTokensSaved += Math.round(savedChars / 4);
          updateBadge(ctx);
          return { messages: parsed.messages };
        }
      }
    } catch {
      // Always fail open
    }
  });

  // 4. Native Code Mode tool: BM25 + Ettin-17M/Jev semantic multi-file query
  pi.registerTool({
    name: "crunch_query",
    label: "Crunch Query",
    description:
      "Code-Mode multi-file/log search: fast local BM25 recall + Jev semantic rerank returning only verbatim matching lines with file:L<start>-L<end> coordinates in 1 turn.",
    parameters: {
      type: "object",
      properties: {
        question: { type: "string", description: "What to find or verify across the files/logs." },
        dir: { type: "string", description: "Directory to scan recursively." },
        ext: { type: "string", description: "Comma-separated extensions, e.g. 'rs,ts,py'." },
        paths: { type: "array", items: { type: "string" }, description: "Explicit file paths to search." },
        top_k: { type: "number", description: "Max verbatim windows to return (default 5)." },
        use_jev: { type: "boolean", description: "Use Jev semantic rerank (default true; falls back to offline Ettin-17M)." },
      },
      required: ["question"],
    },
    async execute(_id, params: any) {
      const args = ["query", params.question];
      if (params.dir) args.push("--dir", params.dir);
      if (params.ext) args.push("--ext", params.ext);
      if (params.top_k) args.push("--top", String(params.top_k));
      if (params.use_jev === false) args.push("--no-jev");
      if (Array.isArray(params.paths)) args.push(...params.paths);
      const out = execFileSync(BIN, args, {
        encoding: "utf8",
        timeout: 15_000,
        maxBuffer: 4 * 1024 * 1024,
      });
      return { content: [{ type: "text", text: out }] };
    },
  });
}
