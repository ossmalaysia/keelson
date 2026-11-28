// Finds, and if needed downloads, the Keelson binary for this platform.
// The binary comes from the GitHub release matching this package's version
// and is checked against the SHA-256 published beside it.
"use strict";
const fs = require("fs");
const os = require("os");
const path = require("path");
const crypto = require("crypto");

const VERSION = require("./package.json").version;
const BASE = (process.env.KEELSON_DOWNLOAD_BASE || `https://github.com/ossmalaysia/keelson/releases/download/v${VERSION}`).replace(/\/+$/, "");

const TARGETS = {
  "linux-x64": "x86_64-unknown-linux-musl",
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "win32-x64": "x86_64-pc-windows-msvc",
  "win32-arm64": "x86_64-pc-windows-msvc", // runs under Windows' x64 emulation
};

function asset() {
  const target = TARGETS[`${process.platform}-${process.arch}`];
  if (!target) {
    throw new Error(`Keelson has no prebuilt binary for ${process.platform}-${process.arch}. Build from source: https://github.com/ossmalaysia/keelson#build-from-source`);
  }
  return `keelson-${target}${process.platform === "win32" ? ".exe" : ""}`;
}

// Prefer the package folder; fall back to the home folder when it is read-only
// (for example a global install done with sudo).
function candidates() {
  const name = asset();
  return [path.join(__dirname, "vendor", VERSION, name), path.join(os.homedir(), ".keelson", "bin", VERSION, name)];
}

function existing() {
  return candidates().find((p) => fs.existsSync(p)) || null;
}

async function get(url) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`HTTP ${res.status} for ${url}`);
  return Buffer.from(await res.arrayBuffer());
}

async function download() {
  const name = asset();
  const [bin, sum] = await Promise.all([get(`${BASE}/${name}`), get(`${BASE}/${name}.sha256`)]);
  const expected = sum.toString("utf8").trim().split(/\s+/)[0].toLowerCase();
  const actual = crypto.createHash("sha256").update(bin).digest("hex");
  if (!/^[0-9a-f]{64}$/.test(expected) || expected !== actual) {
    throw new Error(`checksum mismatch for ${name}: refusing to use the download`);
  }
  let lastError;
  for (const dest of candidates()) {
    try {
      fs.mkdirSync(path.dirname(dest), { recursive: true });
      const tmp = `${dest}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, bin, { mode: 0o755 });
      fs.renameSync(tmp, dest);
      return dest;
    } catch (e) {
      lastError = e;
    }
  }
  throw lastError;
}

async function ensure() {
  return existing() || (await download());
}

module.exports = { ensure, existing, VERSION, BASE };
