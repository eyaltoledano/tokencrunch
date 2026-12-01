#!/usr/bin/env node
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const binName = process.platform === "win32" ? "tokencrunch-bin.exe" : "tokencrunch-bin";
const binPath = path.join(__dirname, binName);
if (!fs.existsSync(binPath)) {
  console.error(
    "tokencrunch binary not installed. Re-run `npm rebuild tokencrunch` or install with `cargo install tokencrunch`."
  );
  process.exit(1);
}

const res = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
process.exit(res.status ?? 1);
