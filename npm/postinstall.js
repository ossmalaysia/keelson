// Fetch the binary at install time so the first run is instant. Never fails
// the install: the launcher downloads on first run if this did not work
// (offline install, --ignore-scripts, a proxy).
"use strict";
require("./lib.js")
  .ensure()
  .catch((e) => console.warn(`keelson: binary not downloaded yet (${e.message}); it will be fetched on first run.`));
