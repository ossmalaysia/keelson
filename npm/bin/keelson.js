#!/usr/bin/env node
"use strict";
const { spawn } = require("child_process");
const { ensure } = require("../lib.js");

ensure().then(
  (bin) => {
    const child = spawn(bin, process.argv.slice(2), { stdio: "inherit" });
    for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(sig, () => child.kill(sig));
    child.on("error", (e) => {
      console.error(`keelson: cannot start ${bin}: ${e.message}`);
      process.exit(1);
    });
    child.on("exit", (code, signal) => process.exit(signal ? 1 : code ?? 1));
  },
  (e) => {
    console.error(`keelson: ${e.message}`);
    console.error("keelson: could not get the Keelson program. Check your connection, or download it from https://github.com/ossmalaysia/keelson/releases");
    process.exit(1);
  },
);
