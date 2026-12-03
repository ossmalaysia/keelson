# Plan: guided remote-access setup (Cloudflare Tunnel) in Keelson

Status: **steps 1-4 are done and committed** (commit `eb75e73`, "Remote access: server-managed
tunnel settings, guided Cloudflare setup, CLI and MCP status"). **Steps 5-7 (UI, docs,
final verification) are still to do.** The finished parts are described in full below, so
the remaining work can be checked against them; do not redesign them.

Resource rules for every build: `export PATH=$HOME/.cargo/bin:$PATH`, `CARGO_BUILD_JOBS=5`,
tests with `-- --test-threads=4`, one cargo command at a time, no background builds,
smoke test on `KEELSON_SMOKE_PORT=8987`. Touch only `engine/`. Never touch
a live install folder or the real `~/.cloudflared`. Tests never call Cloudflare.

---

## 1. Security rules (checkable statements)

Each one is enforced in the place named and pinned by the test named.

| # | Rule | Where | Test |
|---|------|-------|------|
| S1 | A change (POST `login`/`named`/`quick`/`off`/`token`, and `GET login`) is accepted only when **all** of these hold: `local` (direct loopback peer, no `X-Forwarded-For`/`Cf-Connecting-Ip`/`Forwarded` header, loopback `Host`), no `Authorization: Bearer`, `!actor.key`, `actor.scope == Owner`, a UI session cookie, `!server.dev`. | `keelson-core/src/http.rs` `can_change` + `remote_access_route` | T1 |
| S2 | A request relayed by the tunnel is refused even when its headers claim 127.0.0.1 and trust-proxy is on. | the existing `local` rule (reused, not recomputed) | T1 |
| S3 | API keys (owner too) and OAuth tokens never change it. | `bearer.is_none() && !actor.key` | T1 |
| S4 | MCP has only the read tool `remote_access_status`; `keelson_core::route()` answers `GET /api/v1/remote-access` and refuses every other `remote-access` path with 403 `local_only`. | `mcp.rs`, `lib.rs::route` | T3 |
| S5 | Status is readable by admins only: `scope == Owner` or (`!key && all_data`). Through the tunnel it is readable with `can_change: false`. | `keelson-core/src/remote_access.rs::is_admin`, `status` | T1, T3 |
| S6 | When `--tunnel` or `KEELSON_TUNNEL` was given, changes return 409 `set_at_start`, status has `overridden_by` and `can_change: false`. | `http.rs` / `Host::overridden_by` | T2 |
| S7 | Dev mode: every change refused (dev lets local requests in unsigned). | `can_change` (`!self.dev`) and `Manager::change` | T2 |
| S8 | No token or API token in any response, the state file, the audit log or a log line. Logging goes through `remote_access::log` which redacts every registered secret; `Mode` and `Settings` `Debug` print `<token>`/`<set>`; the audit row holds the action only. | `remote_access.rs` `secret`/`redact`/`log` | T4, T6, T9 |
| S9 | Settings, sign-in and state files are mode 0600, written to a new 0600 file then renamed. | `write_private` | T4, T9 |
| S10 | `cloudflared tunnel --config= --no-autoupdate login` runs with `HOME`, `USERPROFILE`, `PATH` = its own new 0700 folder `<data>/remote-access-login/login-<24 hex>`, `XDG_CONFIG_HOME` and every `TUNNEL_*` removed. The folder is removed afterwards; leftovers `login-*` are removed when the server starts. | `run_login`, `sweep_login_dirs` | T8, T9 |
| S11 | Only the `ARGO TUNNEL TOKEN` block of `cert.pem` is read (exactly one block, file <= 64 KiB, ids 32 hex). | `decode_cert` | T7 |
| S12 | DNS: the only write ever sent is `POST /zones/{z}/dns_records` (proxied CNAME to `<tunnel id>.cfargotunnel.com`) and only when the name has **zero** records. Any existing record that is not exactly that CNAME (proxied) for a tunnel this server made means 409 `address_in_use`, nothing written. Checked before creating the tunnel and again after. | `provision` | T5, T6 |
| S13 | A tunnel name used by a tunnel this server did not make: 409 `tunnel_name_in_use`. A made tunnel is remembered in settings (`owned_tunnels`) before the DNS step. | `provision` | T5, T6 |
| S14 | The sign-in (`remote-access-signin.json`) expires after 1 hour and is deleted once a named tunnel is made, or on `off`. `off` also clears the tunnel token from settings. | `SignIn::load`, `Manager::create_named`, `change("off")` | T9 |
| S15 | Cloudflare's own error text never reaches the client; messages are fixed plain-language ones (401/403 -> sign in again, 429 -> busy, else "could not <what>"). The transport only calls `https://api.cloudflare.com/client/v4`, 15 s timeout, no redirects. | `cf`, `Ureq` | T6 |
| S16 | The tunnel token is passed to cloudflared in `TUNNEL_TOKEN`, never on its command line. | `tunnel::command_line` | T9, existing `tunnel_options` |

---

## 2. Files (done)

### `crates/keelson-core/src/remote_access.rs` (new, no process/network code: stays wasm-safe)
```rust
pub type Refusal = (u16, &'static str, String);
pub trait Host: Send + Sync {
    fn status(&self) -> Value;                     // no secrets
    fn overridden_by(&self) -> Option<String>;     // Some("--tunnel") / Some("KEELSON_TUNNEL")
    fn login_state(&self) -> Value;
    fn change(&self, action: &str, body: &Value, by: &str) -> Result<Value, Refusal>;
}
pub fn set_host(h: Option<Arc<dyn Host>>);         // thread-local, set around each request
pub fn host() -> Option<Arc<dyn Host>>;
pub fn is_admin(a: &Actor) -> bool;
pub const LOCAL_ONLY: &str;
pub fn status(actor: &Actor, can_change: bool) -> Result<Value, Refusal>; // adds can_change, change_note, overridden_by
```
Without a host (the Worker) status is `{available:false, mode:"off", ...}` and changes are 404 `not_available`.

### `crates/keelson-core/src/http.rs`
- `Server.remote_access: Option<Arc<dyn Host>>` (None in `Server::new`); `handle()` calls `set_host` before and `set_host(None)` after.
- In `answer`, the arm `Ok(actor) if path == "/api/v1/remote-access" || starts_with("/api/v1/remote-access/")` (after `_ if cross_site`) computes `can_change` (S1) and calls `fn remote_access_route(&self, req, actor, can_change, text) -> (u16, Value)`. Response has `Cache-Control: no-store`. Every POST is audited: entity `_remote_access`, id = action, action text e.g. `remote access: turn on a quick tunnel` (+ ` (refused)`).

### `crates/keelson-core/src/lib.rs` `route()`
`("GET", ["remote-access"])` -> `remote_access::status(actor, false)`; `(_, ["remote-access", ..])` -> 403 `local_only`.

### `crates/keelson-core/src/mcp.rs`
`tools(actor: &Actor)` (was `scope`); adds `remote_access_status` (readOnlyHint true) when `is_admin(actor)`; maps to `GET /api/v1/remote-access`.

### `crates/keelson/src/tunnel.rs`
- `Mode` has a manual `Debug` (hides the token).
- `Remote.source: Option<String>` = `--tunnel` / `KEELSON_TUNNEL` when either was given (even `off`).
- `pub struct State { running, connected, url, started_at, last_restart, restarts, last_error }`.
- `pub struct Tunnel` with `fn state(&self) -> State`, `fn stop(&self)`; `pub fn start(exe, mode, port) -> Arc<Tunnel>`; `pub fn stop()` stops all + runs `on_stop` hooks; `pub fn on_stop(f: fn())`; `pub fn install_signals()` (idempotent).

### `crates/keelson/src/remote_access.rs` (new)
Paths (`Paths::for_server(contract, db)`: the db's folder, or the contract's with PostgreSQL):
`remote-access.json` (settings), `remote-access-state.json` (server state, no secrets),
`remote-access-signin.json` (finished sign-in), `remote-access-login/` (sign-in folders).

Public items: `secret`, `redact`, `write_private`, `Owned`, `Settings {load, save, tunnel_mode, off, quick, with_token}`,
`check_hostname`, `trait Transport { fn send(&self, method, url, bearer, body: Option<&Value>) -> Result<(u16, String), String> }`,
`Ureq`, `Creds`, `decode_cert`, `Zone`, `load_zones`, `SignIn {save, load, zone_names}`, `Made`,
`provision(t, signin, owned, hostname, tunnel_name, port, remember: &mut dyn FnMut(Owned) -> Result<(), String>) -> Result<Made, Refusal>`,
`login_url(line) -> Option<String>`, `run_login(exe, root, t, on_url, cancelled) -> Result<SignIn, String>`,
`kill_login`, `sweep_login_dirs`, `Manager {new, start, trust_proxy, reconcile, status_value, write_state}` (implements `Host`),
`running_state`, `offline_status`, `FromFiles` (status-only `Host` for `keelson mcp`).
Test-only: `capture_logs()`, `logged()`.

Manager behaviour: one `Arc` shared by every request thread; a watcher thread re-reads the settings
file every 2 s (size+mtime) and starts/stops/replaces cloudflared to match, writes the state file
every 4 s; `trust_proxy()` = the flag or a tunnel running (main.rs sets `core.trust_proxy` from it
before every request). One change at a time (`busy` try_lock -> 409 `busy`). Missing cloudflared
or a host other than 127.0.0.1/0.0.0.0 shows as `problem` in the status; the server still starts.

### `crates/keelson/src/main.rs`
Builds the Manager in `serve`, gives it to every `Server`, calls `start()` once the threads are up,
exempts `/api/v1/remote-access/*` from the write lock, gives `keelson mcp` a `FromFiles` host,
dispatches `remote-access` to `remote_access_cli::main`.

### `crates/keelson/src/remote_access_cli.rs` and `help.rs`: see section 4.

---

## 3. Settings file format (`<data>/remote-access.json`, mode 0600)

```json
{
  "mode": "off | quick | named",
  "hostname": "crm.example.com",
  "tunnel_id": "11111111-2222-3333-4444-555555555555",
  "tunnel_name": "keelson",
  "account_id": "<32 hex>",
  "zone_id": "<32 hex>",
  "token": "<tunnel token: secret>",
  "how": "setup | token",
  "owned_tunnels": [{"id": "<uuid>", "account_id": "<32 hex>", "name": "keelson"}],
  "updated_at": "2026-12-02T03:04:05.000Z",
  "updated_by": "aisha"
}
```
Missing file = off. `named` runs only with a valid token. `--tunnel`/`KEELSON_TUNNEL` win over it.

---

## 4. Endpoints and CLI (done)

All JSON. Errors: `{"error": {"code", "message", "field": null}}`.

| Method + path | Who | Body | 200 response |
|---|---|---|---|
| `GET /api/v1/remote-access` | admin, anywhere | - | status (below) |
| `POST /api/v1/remote-access/login` | S1 | `{}` | login state; waits up to 20 s for the link |
| `GET /api/v1/remote-access/login` | S1 | - | login state |
| `POST /api/v1/remote-access/named` | S1 | `{"hostname": "crm.example.com", "tunnel_name": "keelson"}` (name optional, default `keelson`) | status + `"saved": true` |
| `POST /api/v1/remote-access/quick` | S1 | `{}` | status + `saved` |
| `POST /api/v1/remote-access/off` | S1 | `{}` | status + `saved` |
| `POST /api/v1/remote-access/token` | S1 | `{"token": "...", "hostname": "crm.example.com"}` (hostname optional) | status + `saved` |

Status: `available, mode, source ("--tunnel"|"KEELSON_TUNNEL"|"settings"|"none"), public_url, hostname,
tunnel_name, tunnel_id, set_up_by, running, connected, healthy, started_at, last_restart, restarts,
last_error, problem, dev, port, updated_at, updated_by, settings_file, signin, can_change,
change_note?, overridden_by?`.

Login state: `state ("idle"|"waiting"|"approved"|"failed"), approval_url, error, zones: [{id, name}], note`.

Refusal codes: 401 `unauthorized`, 403 `forbidden` (not admin), 403 `local_only`, 403 `cross_site`,
409 `set_at_start`, 409 `dev_mode`, 409 `busy`, 409 `not_signed_in`, 409 `address_in_use`,
409 `tunnel_name_in_use`, 409 `tunnel_changed`, 422 `invalid_hostname`/`invalid_tunnel_name`/`invalid_token`/`unknown_domain`/`domain_not_active`,
502 `cloudflare`, 503 `cloudflared_missing`.

CLI (`keelson remote-access <sub>`; finds the data folder like `serve`: `--db`, `--contract`, `KEELSON_DATA_DIR`):
- `status [--json]` - running server's state file if fresh (<15 s), else the settings.
- `login` - prints the approval link, waits up to 8 min, saves the sign-in, lists domains.
- `named --hostname h [--name n] [--port p]` - signs in first if there is no fresh sign-in, provisions, saves.
- `quick`, `off`.
- `token [--hostname h]` - token from `KEELSON_TUNNEL_TOKEN` or stdin, never argv.
- All changes refuse when the running server's state says `overridden_by`. A running server picks the file up within ~2 s; the CLI waits for the next state write and prints the status.

MCP: `remote_access_status` (no arguments) returns the status with `can_change: false`.

---

## 5. TO DO: UI - Settings > Remote access (`engine/ui/index.html`)

Follow the existing style (`$()`, `api()`, `.box`, `.row`, `.mut`, `.er`, `.warn`, `button.p`, `button.d`). No new CSS beyond what is needed; it must work at phone width (stack rows; `.row` already wraps).

1. Add `'Remote access'` to `PAGES` (`RemoteAccess` key is not allowed with a space in the hash, so use key `Remote`): `PAGES.Remote = () => remotePage()`.
2. In `nav()`, in the `acct` group after `item('Settings',b)`: `if(can('owner')) item('Remote',b,null,'Remote access')`; add `'Remote'` to the group's "has" list (`cur==='Settings'||cur==='Remote'`).
3. In the palette list (line with `['Notifications','Settings','Assets','Connect']`), add `can('owner')?['Remote']:[]`.
4. `async function remotePage()`:
   - Header bar `h2` "Remote access", an `.er` line, a `p.mut` one-liner: "Reach this app from phones and other places through a Cloudflare Tunnel. Nothing is reachable from outside unless you turn it on."
   - `const s = await api('GET','/remote-access')`.
   - **Status card** (`.box`): mode in words (`off` -> "Off: only this computer (and your network, if allowed) can reach Keelson"; `quick` -> "Temporary link"; `named` -> "Your domain"); the address as a link (`target=_blank rel=noopener`) and `address + '/mcp'`; a state line: healthy -> "Connected", running && !connected -> "Connecting...", mode != off && !running -> "Not running"; `last_restart` via `when()`, `restarts`; `problem`/`last_error` in `.er`; `source` when not `settings`/`none`: "Set by <source> when the server started."
   - If `!s.can_change`: append `p.mut` with `s.change_note` or "Changes can only be made on the computer running Keelson." and stop (read-only).
   - Else three/four sections, each a `.box`:
     - **Temporary link**: text "A random https://...trycloudflare.com address. It changes every time the tunnel restarts. For trying things out." Button `Use a temporary link` -> `POST /remote-access/quick` then re-render; while waiting for the URL, poll `GET /remote-access` every 2 s (max 30 s) until `public_url`.
     - **Your domain** (step flow, keep state in a closure variable):
       - Step A: button `Sign in to Cloudflare` -> `POST /remote-access/login`. If the result has `approval_url`: show a prominent link "Open Cloudflare to approve" (`target=_blank rel=noopener`), text "Sign in and choose your domain there, then come back." Poll `GET /remote-access/login` every 2 s until `state` is `approved` or `failed` (stop polling when the page is left: check `cur==='Remote'`).
       - `failed`: show `error` in `.er` and the Sign in button again.
       - Step B (`approved`): a `select` of `zones` (names), an input "Address" prefilled `crm` with the suffix `.<zone>` shown beside it (hostname = `input + '.' + zone`, or the zone itself if the input is empty), an input "Tunnel name" prefilled `keelson`, button `Create and connect` -> `POST /remote-access/named {hostname, tunnel_name}`; on success re-render; on error show the message (e.g. address in use) and stay on step B.
       - If `GET /remote-access/login` already says `approved` when the page opens, start at step B.
     - **Advanced: use a tunnel token** (`details`/`summary`): password input for the token (`autocomplete=off`), input "Address (optional)", button `Use this token` -> `POST /remote-access/token`; clear the token input after the call whatever the result. Text: "From a tunnel made in the Cloudflare dashboard (the long string after --token). Point its route at http://127.0.0.1:<s.port>."
     - **Turn off** (only when `mode !== 'off'`): `button.d` `Turn off` with `confirm('Turn off remote access? People outside this computer lose access at once. The tunnel and DNS record stay in Cloudflare.')` -> `POST /remote-access/off`.
   - Never put a token in the DOM after submit; never log it to the console.
5. Phone: inputs `width:100%` inside the boxes on small screens (use the existing `.row` which wraps); buttons stack.

Check by hand: `keelson serve` on port 8987 with a temp `--db`, open `http://127.0.0.1:8987/#/Remote` as the admin -> buttons shown; open it via `http://localhost:8987` with an `X-Forwarded-For` (curl) -> `can_change:false`. Do not actually connect to Cloudflare.

## 6. TO DO: docs

- `engine/docs/remote-access.md`: new section at the top "Set it up from Keelson (Settings > Remote access)": temporary link; your domain (sign in, approve, address, tunnel name, create and connect: what it creates in Cloudflare, that an address with an existing DNS record is refused and left unchanged, that `off` leaves the tunnel and DNS record in Cloudflare); advanced token; who can change it (S1, plain words) and that the status is visible to admins through the tunnel and over MCP. CLI section with each `keelson remote-access` command. Files section: the three files and their 0600 mode, the sign-in folder, that `~/.cloudflared` is never used. Precedence: `--tunnel`/`KEELSON_TUNNEL` win and the screen says so. Keep the existing sections.
- `engine/skills/keelson/SKILL.md`: a short "Remote access" subsection near the deployment/tunnel part: REST endpoints table (section 4), MCP tool `remote_access_status` (read-only), CLI commands; state that agents must not try to change it over MCP or with an API key, and should run `keelson remote-access ...` on the server machine instead (asking the person first, since it exposes the app).
- `engine/LEARNING.md`: one line if anything failed while doing 5-7.
- Vendor-neutral wording, no business names.

## 7. TO DO: final verification (one command at a time)

1. `cargo test --workspace -- --test-threads=4`
2. `cargo build --release -p keelson && KEELSON_SMOKE_PORT=8987 python3 scripts/smoke.py target/release/keelson`
3. `cargo build -p keelson-worker --target wasm32-unknown-unknown --release` (the Worker must build: no process/tunnel code in `keelson-core`).
4. If `guides_tests`/`skills_tests` pin `SKILL.md` content, keep them passing.
5. Commit per feature, subject `Remote access: ...`, body = what changed + how tested, ending with the two trailer lines (Co-Authored-By / Claude-Session) used in `eb75e73`.

---

## 8. Test fakes (done, in `crates/keelson/src/remote_setup_tests.rs`)

- **Fake host** `Fake` (implements `Host`): records `"<action> by <name>"` calls; `overridden` option. Used to prove refused requests never reach the host.
- **Fake Cloudflare API** `FakeApi` (implements `Transport`): asserts the URL is Cloudflare's API and the bearer is the test API token, **panics on any PUT/PATCH/DELETE under `/dns_records`**, records `(method, path)`, answers from a closure wrapped in Cloudflare's envelope (`success:false` + `"secret detail"` message for non-2xx). `cloudflare(records)` builds an account with zone `example.com`, no tunnels, `records` for `crm.example.com`.
- **Fake cloudflared** `fake_cloudflared(dir)` (unix shell script, uses absolute `/bin/mkdir`, `/bin/cat`, `/bin/sleep` because PATH is isolated): appends its args and `HOME`/`PATH`/`TUNNEL_TOKEN` presence to `seen.txt`; for `login` prints the approval link to stderr, writes a test `cert.pem` into `$HOME/.cloudflared/`, exits 0; otherwise prints `Registered tunnel connection` and `exec sleep 30`.

## 9. Tests (done; all pass: `cargo test -p keelson remote_ -- --test-threads=4`, 23 tests incl. the older ones)

1. **T1 `only_an_admin_on_this_machine_can_change_remote_access`** - owner cookie + loopback peer + `Host: 127.0.0.1:8080` -> 200, host called once, status `can_change:true`, one audit row. Then each of: `Cf-Connecting-Ip: 127.0.0.1`, `X-Forwarded-For`, `Forwarded`, public Host, peer 192.0.2.5, owner API key, owner key + cookie, build key, builder session (403), no sign-in (401), cross-site Origin (403) - for all five actions - is refused and the host is never called. Status through the tunnel: 200 with `can_change:false` and the note; owner key reads it with `can_change:false`; builder session/key get 403.
2. **T2 `dev_mode_and_a_flag_refuse_changes`** - dev mode refuses with and without a cookie; `overridden_by = KEELSON_TUNNEL` -> 409 naming it, status `can_change:false`, `overridden_by` set; host never called.
3. **T3 `mcp_reads_the_status_and_cannot_change_it`** - owner key: the only `remote*` tool is `remote_access_status`, readOnlyHint true, call returns `mode:off, can_change:false`; build key: tool not listed and call is an error; `route()` with an owner actor refuses POST quick/off and GET login with 403 `local_only`.
4. **T4 `settings_file_is_private_and_the_token_never_shows`** - saved file is 0600; load round-trips; `Debug` of settings and mode hides the token; bad token -> `invalid_token`, bad hostname -> `invalid_hostname`; offline status shows `named` + `https://crm.example.com` and not the token; `redact` replaces it.
5. **T5 `named_setup_makes_the_tunnel_address_and_token`** - empty DNS: tunnel created, remembered (`remember` called with the new id), only writes are POST tunnel, POST dns_records, PUT configurations; hostname lowercased; again with our record and owned tunnel: no POST at all; an address outside the signed-in zones -> `unknown_domain`; no secret in logs.
6. **T6 `an_address_in_use_is_never_replaced`** - for an A record, a foreign CNAME, our CNAME unproxied, ours + a TXT, each with and without owning the tunnel: 409 `address_in_use`, message says "left unchanged", only GETs sent. Our record but tunnel not owned: refused. Foreign tunnel with the same name: `tunnel_name_in_use`, only GETs. A 403 from Cloudflare: 502 with "Sign in to Cloudflare again", no "secret detail".
7. **T7 `approval_link_and_certificate_are_read`** - the link is found bare, padded and inside HTML; rejected: look-alike domain, empty query, http, userinfo. `decode_cert` reads account/zone/token past a private key block; rejects a bad id, bad base64, two token blocks.
8. **T8 `sign_in_runs_cloudflared_in_a_folder_of_its_own`** (unix) - `run_login` with the fake cloudflared gets the link via `on_url`, returns the zone; cloudflared got `tunnel --config= --no-autoupdate login`; its HOME and PATH were a folder under the login root (not the real HOME); that folder is gone afterwards and the root is empty; API token not logged.
9. **T9 `the_server_follows_the_settings_without_a_restart`** (unix) - a stale `login-old` folder is swept at start; via REST: `token` -> connected, `trust_proxy()` true, status named/settings/`https://crm.example.com`/healthy, `last_restart` set, token not on cloudflared's command line, settings and state files 0600; `off` -> not running, trust-proxy off, token removed from settings; `login` -> approval link, `GET login` -> approved with zones, sign-in file 0600; `named` -> connected with the tunnel id, sign-in file deleted, settings `how:setup` with one owned tunnel; `quick` replaces it; a direct file edit to off (as the CLI does) is picked up; neither token appears in any response, the state file, the logs or the audit rows; 5 audit rows.

Tests to add with step 5-6 (implementer):
10. **T10 `ui_has_the_remote_access_page`** (in `remote_setup_tests.rs`): `include_str!("../../../ui/index.html")` contains `remotePage`, `/remote-access/login`, `Create and connect`, `Use a temporary link`, `Turn off`, `changes can only be made on the computer running Keelson` (case-insensitive), and does not contain `console.log(` near the token input.
11. **T11 `help_and_skill_name_remote_access`**: `help::command("remote-access")` is `Some` and mentions `named --hostname`; `skills/keelson/SKILL.md` mentions `remote_access_status` and `keelson remote-access`.
