# Remote access: Keelson behind a Cloudflare Tunnel

`keelson serve` can run Cloudflare's `cloudflared` for you, so a server on your own machine (a Mac
at the office, say) is reachable at an https address without opening a port. Nothing is exposed
unless you ask: a tunnel is never on by default, and never in `keelson dev`.

For the Cloudflare side in depth (Access, connecting Claude, the security checklist) see
[deploy-cloudflare.md](deploy-cloudflare.md).

## Set it up from Keelson (Settings > Remote access)

Install `cloudflared` on the server machine first (for example, `brew install cloudflared`
on macOS). Start `keelson serve`, sign in as an admin at `http://localhost:8080` on that
machine (use your server's port), and open **Settings > Remote access** in the Account menu.
The status card shows the address, its `/mcp` endpoint, connection state, restarts and any problem.

- **Temporary link:** press **Use a temporary link**. Keelson waits for a random
  `https://...trycloudflare.com` address and shows it when ready. It changes whenever
  the tunnel restarts; use it for trying things out.
- **Your domain:** press **Sign in to Cloudflare**, then **Open Cloudflare to approve**.
  Sign in and choose your domain there, then return to Keelson. Choose a domain, enter
  the **Address** prefix (`crm` gives `crm.example.com`; empty uses the domain itself),
  and a **Tunnel name** (default `keelson`). Press **Create and connect**. Keelson creates
  a tunnel in your Cloudflare account, a proxied CNAME pointing the address to it, and
  a route to `http://127.0.0.1:<port>`, then saves the tunnel token privately and connects.
  An address with an existing DNS record is refused and left unchanged, except for the
  exact proxied CNAME of a tunnel this server previously made, which it can reuse.
  A tunnel name belonging to a tunnel this server did not make is also refused.
- **Advanced: use a tunnel token:** paste the long string after `--token` from a tunnel
  made in the Cloudflare dashboard, optionally enter its address, and press **Use this
  token**. Configure that tunnel's route to `http://127.0.0.1:<port>` in the dashboard.
  The token field clears on submit, including when the request fails.
- **Turn off:** confirm to stop remote access immediately. The saved tunnel token and
  sign-in are removed. The tunnel and DNS record stay in Cloudflare; remove those in
  the dashboard if you no longer need them.

Only an admin signed in to the built-in UI on the computer running Keelson can change
these settings. The browser must connect directly through a loopback address such as
`localhost` or `127.0.0.1`, with a local Host and a UI session cookie, without forwarding
headers or a bearer credential. Changes through a tunnel, another proxy, another machine,
an API key (even an admin key), an OAuth token or MCP are refused. Changes are also
unavailable in dev mode. Admins can still read status through the tunnel and through
MCP's read-only `remote_access_status` tool; the page explains why changes are unavailable.

### Startup settings take precedence

`--tunnel` and `KEELSON_TUNNEL` take precedence over saved settings, including when set
to `off`. The screen says **Set by `<source>` when the server started.** and becomes
read-only. Remove the startup option or environment variable and restart Keelson to
manage remote access from the screen or CLI. Ordinary saved changes need no server restart.

## Guided setup from the CLI

Run these on the server machine, using the same data folder as `serve`. Every command
accepts `--db <path>` and `--contract <path>`; `KEELSON_DATA_DIR` sets their default folder.
The CLI needs permission to write that folder. Ask the person before exposing their app.

| Command | What it does |
|---|---|
| `keelson remote-access status [--json]` | Shows the running server's status when fresh (under 15 seconds old), otherwise the saved settings. |
| `keelson remote-access login` | Prints an approval link, waits up to 8 minutes, saves the sign-in and lists domains. |
| `keelson remote-access named --hostname crm.example.com [--name keelson] [--port 8080]` | Signs in if needed, creates or reuses a tunnel made here, sets up the address and route, and saves settings. Use the server's port. |
| `keelson remote-access quick` | Saves temporary-link mode. |
| `keelson remote-access off` | Stops remote access and clears the saved token and sign-in; leaves Cloudflare resources in place. |
| `keelson remote-access token [--hostname crm.example.com]` | Reads a tunnel token from `KEELSON_TUNNEL_TOKEN` or stdin, never a command-line argument. |

A running server picks up saved settings within about 2 seconds; the CLI waits for its
next state report. A stopped server uses them on its next start. Changes are refused
when the running server reports a `--tunnel` or `KEELSON_TUNNEL` override.

## Remote-access files

These live in `remote-access/` beside the database (beside the contract when using
PostgreSQL). Keelson creates this subfolder with mode `0700`. On Unix it must be
owned by the running user, must not be group/world-writable, and must not be a
symlink. The data folder must also belong to that user and be a real directory;
group-writable folders (for example Ubuntu's `0775`) are allowed, world-writable
folders are refused. Existing files in the old data-folder locations are moved
once, under a lock. All remote-access files have mode `0600`.

| File | Contents |
|---|---|
| `remote-access.json` | Saved mode, address, tunnel token and the tunnels this server made. A missing file means off. |
| `remote-access-state.json` | The running server's status for CLI/MCP readers; no secrets. |
| `remote-access-signin.json` | Temporary Cloudflare sign-in credentials. Usable here for one hour, removed on expiry, after creating a named tunnel or turning remote access off. |
| `remote-access.lock` | Cross-process mutation lock. |
| `remote-access-revision` | Revision that cancels stale setup work. |
| `.migrated` | Completion marker for migration from the old locations. |
| `remote-access-login/login-<random>/attempt.json` | Marker identifying a Keelson login attempt. |
| `remote-access-login/login-<random>/attempt.lock` | Lock protecting a live login from cleanup. |
| `remote-access-login/login-<random>/.cloudflared/cert.pem` | Temporary Cloudflare certificate, deleted with the attempt folder. |

Each sign-in runs in its own `0700` folder under `remote-access-login/login-<random>`.
That folder is removed afterwards. The server watcher (about every 2 seconds) and
every CLI command remove expired sign-ins and sweep marked, unlocked leftover
login folders, including those left by an interrupted CLI login. Active, locked
attempts and unmarked folders are preserved. Temporary `.remote-<random>` files
are used for atomic private writes.
Deleting local credentials does not revoke them at Cloudflare: the Cloudflare API
token stays valid at Cloudflare until you revoke it there.
Guided sign-in never uses the real `~/.cloudflared` directory. Tokens are not returned
in status, logged or placed on cloudflared's command line.

## Before anything: the admin account

Create the admin on the server machine first (`keelson user add --name <you> --role owner`, or open
`http://localhost:8080` there). Through a tunnel, creating the first account needs the setup code
printed in the server console, so a stranger who finds the address cannot claim the server, but do
it locally anyway.

## Quick tunnel (testing, minutes not days)

```sh
brew install cloudflared            # once
keelson serve --tunnel quick
```

Keelson starts `cloudflared tunnel --no-autoupdate --url http://127.0.0.1:<port>` and prints:

```
keelson: tunnel address: https://<random words>.trycloudflare.com   (MCP: https://.../mcp)
```

The address changes every time cloudflared restarts. Quick tunnels have no uptime guarantee and no
Cloudflare Access; use them to try things out.

## Named tunnel (company use, your own domain)

1. In the Cloudflare dashboard: **Networking > Tunnels > Create a tunnel** (type cloudflared). Copy the
   token from the install command (the long string after `--token`). You do not need to run that
   install command.
2. Add a **Published application** route: your hostname (e.g. `crm.example.com`), service
   `http://127.0.0.1:8080` (use `127.0.0.1`, not `localhost`: Keelson listens on IPv4).
3. Run Keelson with the token. Prefer the environment variable, so the token is not in your shell
   history:

   ```sh
   export KEELSON_TUNNEL='<token>'
   keelson serve --public-url https://crm.example.com
   ```

Keelson passes the token to cloudflared in its environment (`TUNNEL_TOKEN`), not on its command
line. As a service, do not give Keelson the token (a service definition is readable by every user):
install cloudflared as its own service (`sudo cloudflared service install <token>`) and Keelson with
`keelson service install --trust-proxy --public-url https://crm.example.com`. `keelson service
install` refuses `--tunnel <token>`; `--tunnel quick` and `--trust-proxy` are passed through.

## What `--tunnel` does

- Finds `cloudflared` on PATH (also `/opt/homebrew/bin`, `/usr/local/bin`), or `--cloudflared <path>` /
  `KEELSON_CLOUDFLARED`. If it is missing, the server does not start and says how to install it.
- Starts it once the server is listening, restarts it if it exits (1 s, 2 s, 4 s ... up to 60 s
  between tries), and stops it when the server stops (Ctrl-C, SIGTERM from launchd/systemd).
  If Keelson is killed with `kill -9`, cloudflared is left running; stop it yourself.
- Turns on `--trust-proxy` (below).
- Refuses to run with `keelson dev` or `serve --dev`: dev mode lets requests from this machine in
  without signing in.

At start Keelson prints one line saying how it can be reached:

```
keelson: exposure: listening on 127.0.0.1:8080 (this machine only); public URL: ...; trust-proxy: on (...); tunnel: quick (...)
```

## `--trust-proxy` (`KEELSON_TRUST_PROXY=1`)

For any tunnel or reverse proxy running **on the same machine**. For a connection from 127.0.0.1,
Keelson takes the client's address from `Cf-Connecting-Ip`, else the first `X-Forwarded-For` entry.
From anywhere else those headers are ignored (anyone can write them) and the connection's own
address is used. Without the flag the headers are never believed. With a local proxy other than
cloudflared, make it overwrite `X-Forwarded-For` rather than append to it: otherwise the first entry
is whatever the client sent.

The client address is recorded in the audit log (`ip`, next to `actor` and `surface`) and drives
the sign-in brake:

- 5 wrong passwords for a user name **from one address** lock that name for that address for a
  minute. Someone else guessing at your name does not lock you out.
- 20 wrong passwords from one address, on any names, lock that address out of signing in for 10
  minutes.
- 50 wrong passwords for one name from all addresses together lock the name for 10 minutes, so
  guessing spread over many addresses is still capped.
- When the address is not known to be real (requests from this machine, or through a proxy that is
  not trusted, where every client shares the proxy's address), it is as before: 5 wrong passwords
  lock the name for a minute.

A request relayed by a tunnel or proxy is **never** treated as coming from this machine, even if its
headers claim 127.0.0.1: it always needs a sign-in, and the setup code for the first account.

If cloudflared runs elsewhere (another container, as in `docker-compose.yml`'s `tunnel` profile),
its connections are not from 127.0.0.1, so `--trust-proxy` has no effect there: the audit log shows
the connector's address and the per-name brake applies.

## Security headers

Every response carries `X-Content-Type-Options: nosniff`,
`Referrer-Policy: strict-origin-when-cross-origin` and `X-Frame-Options: DENY` (documents use
`SAMEORIGIN`: the UI shows them in a frame of its own). When the server is reached over https
(`--public-url https://...`, or `X-Forwarded-Proto: https` from the tunnel) it also sends
`Strict-Transport-Security: max-age=31536000`.

## Cloudflare Access and `/mcp`

Putting a Cloudflare Access browser login in front of the hostname protects the UI, but AI clients
cannot pass it: Claude's servers and command-line clients cannot complete a browser login. If AI
clients should connect, leave `/mcp`, `/oauth/*` and `/.well-known/*` outside the Access policy
(or skip Access): Keelson's own sign-in protects them. Quick tunnels cannot have Access at all.

## Connecting an AI agent over MCP through the tunnel

The MCP endpoint is `<tunnel address>/mcp` (Streamable HTTP, JSON responses).

- **Claude (claude.ai, Desktop) custom connector:** URL `https://crm.example.com/mcp`, OAuth client
  fields empty. Each person presses Connect, signs in with their own Keelson account and presses
  Allow. Start Keelson with `--public-url` set to that address.
- **Claude Code or another agent with a key:** create an API key in Settings (scope `use` or `build`),
  then

  ```sh
  claude mcp add --transport http keelson https://crm.example.com/mcp --header "Authorization: Bearer <key>"
  ```

  Leave the header out to sign in through the browser (OAuth) instead.
- Check: `curl -s -X POST https://crm.example.com/mcp` without credentials returns 401.

AI clients are capped at Builder: they can propose contract changes, never approve them.
