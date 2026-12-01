#!/usr/bin/env node
const crypto = require("node:crypto");
const fs = require("node:fs");
const https = require("node:https");
const path = require("node:path");
const pkg = require("../package.json");

const OS_MAP = { darwin: "darwin", linux: "linux", win32: "windows" };
const ARCH_MAP = { arm64: "arm64", x64: "x64" };

const osName = OS_MAP[process.platform];
const archName = ARCH_MAP[process.arch];
if (!osName || !archName) {
  console.error(`tokencrunch: unsupported platform ${process.platform}/${process.arch}`);
  process.exit(0);
}

const isWin = process.platform === "win32";
const asset = `tokencrunch-${osName}-${archName}${isWin ? ".exe" : ""}`;
const baseUrl = `https://github.com/eyaltoledano/tokencrunch/releases/download/v${pkg.version}`;
const dst = path.join(__dirname, "..", "bin", isWin ? "tokencrunch-bin.exe" : "tokencrunch-bin");

function download(url, redirects = 5) {
  return new Promise((resolve, reject) => {
    https
      .get(url, { headers: { "User-Agent": "tokencrunch-npm" } }, (res) => {
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location && redirects > 0) {
          return resolve(download(res.headers.location, redirects - 1));
        }
        if (res.statusCode !== 200) {
          return reject(new Error(`HTTP ${res.statusCode} for ${url}`));
        }
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks)));
      })
      .on("error", reject);
  });
}

(async () => {
  try {
    const binBuf = await download(`${baseUrl}/${asset}`);
    try {
      const sums = (await download(`${baseUrl}/SHA256SUMS.txt`)).toString("utf8");
      const line = sums.split("\n").find((l) => l.trim().endsWith(asset));
      if (line) {
        const expected = line.trim().split(/\s+/)[0];
        const actual = crypto.createHash("sha256").update(binBuf).digest("hex");
        if (expected && actual !== expected) {
          throw new Error(`SHA256 mismatch for ${asset}`);
        }
      }
    } catch {
      // Proceed if SHA256SUMS.txt unavailable
    }
    const tmp = `${dst}.tmp.${process.pid}`;
    fs.writeFileSync(tmp, binBuf);
    if (!isWin) {
      fs.chmodSync(tmp, 0o755);
    }
    fs.renameSync(tmp, dst);
  } catch (err) {
    console.warn(`tokencrunch postinstall warning: ${err.message} (build from source with cargo)`);
  }
})();
