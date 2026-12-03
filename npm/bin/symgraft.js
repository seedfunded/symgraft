#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const binName = process.platform === "win32" ? "symgraft.exe" : "symgraft";
const vendorBin = path.join(__dirname, "..", "vendor", binName);

const executable = fs.existsSync(vendorBin) ? vendorBin : binName;

const result = spawnSync(executable, process.argv.slice(2), {
  stdio: "inherit",
});

if (result.error) {
  if (result.error.code === "ENOENT") {
    console.error(
      "symgraft binary not found. Run `npm rebuild symgraft` or install via `cargo install symgraft`."
    );
    process.exit(1);
  }
  console.error(result.error.message);
  process.exit(1);
}

process.exit(result.status ?? 1);
