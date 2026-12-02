"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const https = require("node:https");
const path = require("node:path");
const { execFileSync } = require("node:child_process");

const pkg = require("../package.json");
const REPO = "seedfunded/symgraft";
const VERSION = pkg.version;

const TARGETS = {
  "darwin-arm64": { asset: "symgraft-darwin-arm64.tar.gz", bin: "symgraft" },
  "darwin-x64": { asset: "symgraft-darwin-x64.tar.gz", bin: "symgraft" },
  "linux-x64": { asset: "symgraft-linux-x64.tar.gz", bin: "symgraft" },
  "win32-x64": { asset: "symgraft-win32-x64.zip", bin: "symgraft.exe" },
};

function fetchBuffer(url, redirects = 5) {
  return new Promise((resolve, reject) => {
    https
      .get(url, { headers: { "User-Agent": "symgraft-npm-installer" } }, (res) => {
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
          if (redirects <= 0) {
            return reject(new Error("Too many redirects while downloading symgraft"));
          }
          return resolve(fetchBuffer(res.headers.location, redirects - 1));
        }
        if (res.statusCode !== 200) {
          return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
        }
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => resolve(Buffer.concat(chunks)));
        res.on("error", reject);
      })
      .on("error", reject);
  });
}

async function main() {
  if (process.env.SYMGRAFT_SKIP_DOWNLOAD === "1") {
    return;
  }

  const key = `${process.platform}-${process.arch}`;
  const target = TARGETS[key];
  if (!target) {
    console.warn(
      `[symgraft] No prebuilt binary for ${key}; falling back to PATH/cargo install.`
    );
    return;
  }

  const vendorDir = path.join(__dirname, "..", "vendor");
  fs.mkdirSync(vendorDir, { recursive: true });
  const binPath = path.join(vendorDir, target.bin);
  if (fs.existsSync(binPath)) {
    return;
  }

  const base = `https://github.com/${REPO}/releases/download/v${VERSION}`;
  const archiveUrl = `${base}/${target.asset}`;
  const sumsUrl = `${base}/SHA256SUMS.txt`;

  try {
    const [archiveBuf, sumsBuf] = await Promise.all([
      fetchBuffer(archiveUrl),
      fetchBuffer(sumsUrl),
    ]);

    const expectedLine = sumsBuf
      .toString("utf8")
      .split(/\r?\n/)
      .find((line) => line.trim().endsWith(target.asset));

    if (!expectedLine) {
      throw new Error(`Checksum entry missing for ${target.asset}`);
    }
    const expectedHash = expectedLine.trim().split(/\s+/)[0].toLowerCase();
    const actualHash = crypto.createHash("sha256").update(archiveBuf).digest("hex");
    if (actualHash !== expectedHash) {
      throw new Error(
        `SHA-256 mismatch for ${target.asset}: expected ${expectedHash}, got ${actualHash}`
      );
    }

    const archivePath = path.join(vendorDir, target.asset);
    fs.writeFileSync(archivePath, archiveBuf);

    if (target.asset.endsWith(".tar.gz")) {
      execFileSync("tar", ["-xzf", archivePath, "-C", vendorDir]);
      fs.chmodSync(binPath, 0o755);
    } else {
      execFileSync("powershell", [
        "-NoProfile",
        "-Command",
        `Expand-Archive -Path '${archivePath}' -DestinationPath '${vendorDir}' -Force`,
      ]);
    }
    fs.unlinkSync(archivePath);
  } catch (err) {
    console.warn(
      `[symgraft] Could not download prebuilt binary (${err.message}). You can still install from source via \`cargo install symgraft\`.`
    );
  }
}

main();
