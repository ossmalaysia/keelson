# Backups

Settings → Backups stores encrypted copies in Cloudflare R2, any S3-compatible
store, or a local/network folder. Configure backups before real data goes in.
PostgreSQL needs its database tools. Cloudflare Workers have neither local
files nor a long-running scheduler; the page explains this instead of offering
setup. Backups for a Worker through an R2 binding are on the
[roadmap](roadmap.md) (item 18); until then Cloudflare's 30-day point-in-time
recovery of the Durable Object is the safety net there.

## Setup

An owner chooses the provider and saves settings. For R2 there are three ways
to connect: **this server's Cloudflare login** (Wrangler), **Sign in with
Cloudflare**, when the server has a Cloudflare OAuth client (below), or a
pasted API token. Backups are set up once for the whole server, so on a server
someone installs, the Wrangler login is the simplest.

### This server's Cloudflare login (Wrangler)

Whoever installs Keelson runs, once, on the server:

```sh
npx wrangler login        # or: wrangler login
```

In Settings → Backups the owner picks **Connect with: This server's
Cloudflare login (Wrangler)**, then **Show my accounts**, picks the account and
bucket, and saves. Keelson saves no token or key to disk: before it uses R2 it runs
`wrangler auth token --json`, which returns a current token and renews
Wrangler's login on its own. Keelson asks again after five minutes.

- Keelson runs `wrangler` from its PATH. A service started by launchd or
  systemd often has a short PATH: set `KEELSON_WRANGLER` to the full path
  (for example `/opt/homebrew/bin/wrangler`), and run the service as the user
  who ran `wrangler login`, since Wrangler keeps its login in that user's home.
- `CLOUDFLARE_API_TOKEN` in the service's environment also works: Wrangler
  returns it instead of its login. A global API key (`CLOUDFLARE_API_KEY`) is
  refused, since R2 needs a bearer token.
- Uploads use a single PUT through Cloudflare's REST API, with the same 300 MB
  cap and size-based timeout as the sign-in below.
- To stop, run `wrangler logout` on the server, or switch the setting.

### Sign in with Cloudflare

The owner selects **Sign in with Cloudflare**, approves R2 access on
Cloudflare's own page, and comes back to Settings → Backups to choose the
account and bucket. Keelson uses the OAuth 2.0 authorization code flow with
PKCE (S256); the browser carries only the one-time code, which the server
exchanges once, within ten minutes of starting. The tokens stay on the
server in `backups/cloudflare.json` (mode 0600, beside `settings.json`) and
are never returned by status or settings.

A sign-in has no S3 keys (R2's S3 API only accepts keys derived from an API
token), so signed-in backups use the Cloudflare REST API for R2 objects
(`/accounts/{account}/r2/buckets/{bucket}/objects`). Each run renews the
short-lived access token with the refresh token and saves the renewal before
using it, since Cloudflare may rotate refresh tokens. The REST API takes at
most 300 MB in a single PUT. A larger archive fails with a message to connect
with an API token instead. Uploads get 60 seconds plus one second per 256 KiB,
with a minimum of two minutes and a maximum of 30 minutes. S3 uploads use the
same rule for the object or each multipart part, and for multipart completion
based on the full object size. Other requests keep a two-minute timeout, and
connections have a 15-second timeout. If Cloudflare stops renewing access,
the first failed run notifies owners. **Disconnect Cloudflare** revokes the refresh token
(best effort) and deletes the saved tokens.

Set up the client once per server:

1. In the Cloudflare dashboard, **Manage Account → OAuth clients → Create
   client**: authorization code grant, token authentication method `none`
   (PKCE) or a client secret, scopes `account-settings.read`,
   `workers-r2.write` and `offline_access`, and the redirect URL
   `https://<your app address>/connect/callback`.
2. Start the server with `KEELSON_CLOUDFLARE_CLIENT_ID` (and
   `KEELSON_CLOUDFLARE_CLIENT_SECRET` for a client with a secret).
   `KEELSON_CLOUDFLARE_SCOPES` overrides the scopes.

A new client is private: only members of the Cloudflare account that created
it can sign in. Making it public (any Cloudflare user) needs a verified domain
and cannot be undone. A Cloudflare account administrator can also block
outside OAuth apps; a pasted token still works then.

### API token

**Create a Cloudflare token** opens the token creation page with R2 edit and
Account Settings read selected.
Paste a user API token, verify it, choose an account, then list or create a
bucket. Keelson derives the S3 access key from the verified token id and the
S3 secret from SHA-256(token), encoded as lowercase hex. An account token is
not supported by the user-token verification endpoint.

For S3, supply endpoint origin, region, bucket, access key and secret. Select
path-style addressing for stores that require it. For a folder, enter a path
on the server (not the browser's computer). Use a separate disk or network
mount for protection from disk loss. Check connection writes, reads and
deletes a test object. Back up now uses the saved settings.

Save the recovery key in a password manager when the dialog appears:
**Without this key no one can open a backup. Store it in your password manager.**
It is 32 random bytes encoded as `KBK1-` and thirteen groups of four uppercase
RFC 4648 base32 characters, without `=` padding. Rotation shows a new key once;
old archives still need the old key. Tokens, access keys, secrets and recovery
keys are never returned by status or later settings updates. Blank credential
fields preserve saved values. Only initial setup and explicit rotation return
the newly generated recovery key.

The server stores `backups/settings.json` and `backups/status.json` beside the
database, with mode 0600 inside a private directory (0700 on Unix), using
atomic file replacement. Settings include the recovery key for unattended
runs. These files are not archive members; keep the recovery key separately.
Do not add settings to git. The server user must own the files.

## Schedule and status

Daily time uses the app's configured time zone (UTC by default). `keelson
serve` checks at least once per minute, starting immediately. Once a backup succeeds
today it will not run again automatically today. If yesterday's run was
missed, startup catches up even before today's scheduled time. Scheduled
failures wait 5, 15, 30, then 60 minutes between retries, measured from the
end of each attempt and capped at the next daily slot. That slot starts the
sequence over. The retry time survives a restart or an interrupted attempt.
Saving settings clears the wait. Manual runs can start during a wait or with
the schedule off. A failed manual run leaves the retry timing as it was, and
any success clears it. A process lock permits only one run or settings change
at a time, including local CLI runs.

Status records attempt, success, error, size in bytes, duration in milliseconds,
next run and the newest N run results. A crash leaves an interrupted-attempt
error visible. Provider-list failures are shown separately. The first failure
in an outage adds an in-app notification for owners, and the first success
adds a recovery notification. Pending notifications are retried on the next
scheduler tick. Each new entry in `status.runs` includes `detail`, a redacted
provider diagnostic or fixed local error message on failure and `null` on
success. The server logs the same diagnostic with the elapsed run time.

Status returns the last fetched archive list and its `listed_at` time. If the
list is more than five minutes old, one background refresh starts and status
returns immediately. If a refresh fails, status keeps the list and timestamp,
reports `list_error`, and retries in the background on the next visit. Status
waits for the provider when there is no list for the current settings and run
history. Status can use the cached list while a run is in progress. A completed
run, settings update, provider check or Cloudflare sign-in change clears the
list. The server fetches the list in the background at startup when backups are
configured, and refreshes it after a scheduled run finishes.

Retention defaults to 30. Only this app's `keelson-<app>-<UTC
YYYYMMDD-HHMMSS>.kbak` objects are considered. After a successful upload the
oldest objects beyond N are deleted. An upload failure never triggers retention.
A retention failure is a failed run, even though its new archive may exist.

## REST and MCP

All routes are beneath `/api/v1`. Reading status needs build or owner scope;
all mutations and Cloudflare helpers need owner scope. Normal HTTP session,
API-key and CSRF rules apply. Restore is CLI only.

| Route | Purpose |
|---|---|
| `GET /backups` | Returns public settings, status and the provider archive list. `listed_at` is the UTC time of the last successful listing, when available. `cloudflare_signin` and `wrangler.available` describe the R2 connections this server offers. |
| `PUT /backups/settings` | Partial settings update; initial setup returns recovery key once |
| `POST /backups/run` | Run now; returns archive name and size |
| `POST /backups/check` | Check saved provider |
| `POST /backups/r2/verify` | `{token}`, `{wrangler: true}` or `{}` (saved sign-in); returns account ids/names, never token id or credentials |
| `POST /backups/r2/buckets` | `{token, account}` (or `wrangler: true` / no token, as above); returns bucket names |
| `POST /backups/r2/create-bucket` | `{token, account, bucket}` (or `wrangler: true` / no token, as above); creates a bucket |
| `POST /backups/cloudflare/start` | `{origin}`; returns the Cloudflare sign-in `url` to open. The redirect is always `<origin>/connect/callback` |
| `POST /backups/cloudflare/finish` | `{state, code}` from the callback; saves the sign-in, returns account ids/names |
| `POST /backups/cloudflare/disconnect` | Revokes and deletes the saved sign-in |

Without `token`, the R2 `verify`, `buckets` and `create-bucket` helpers use the
saved sign-in (`verify` then only lists accounts). `GET /backups` reports
`cloudflare_signin` (`available`, `connected`, `callback_path`).

Settings fields: `provider` (`folder`, `s3`, `r2`), `auth` (R2 only: `token`,
`signin` or `wrangler`), `path`, `endpoint`, `region`,
`bucket`, `account`, `access_key`, `secret_key`, `token`, `path_style`, `enabled`,
`time` (`HH:MM` in the app's time zone), `keep` (positive number). `rotate_key: true` generates and returns
a new recovery key. Clients cannot supply a recovery key in settings.

MCP exposes `backup_status` for builders and owners, and `backup_now` for
owners. Stdio MCP has the same scope checks. The UI is a client of these REST
routes; it has no separate backup implementation.

## CLI and restore

```
keelson backup --out /safe/local-copy
keelson backup --to settings --db /srv/app/keelson.db --contract /srv/app/contract.yaml
keelson backup list --db /srv/app/keelson.db
keelson backup check --db /srv/app/keelson.db
keelson backup --to folder:/mnt/backups --keep 30
keelson backup decrypt /mnt/backups/keelson-app-20261203-020000.kbak --key <recovery-key> --out /scratch/opened
keelson restore <name-or-file> --key <recovery-key> --out /scratch/restored
```

`--out` remains the original unencrypted consistent database/contract/files
copy. `--to settings` uses the saved provider, key and retention and records
status and notifications. `list`, `check` and restore by name default to saved
settings, or accept `--to folder:…`, `--to s3` or `--to r2` with the existing
provider options. `KEELSON_DATA_DIR`, `--db` and `--contract` locate the app.
Direct S3 uses `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`; direct R2 uses
`CLOUDFLARE_API_TOKEN`. See `keelson backup --help` for provider flags.

Decrypt and restore both authenticate, decompress and verify the archive into
a new or empty folder. They refuse a non-empty destination and never replace
the running app. After inspecting restored files, stop the old server and
start `keelson serve --db /scratch/restored/keelson.db --contract
/scratch/restored/contract.yaml`. The restored `files/` stays beside that
database. Set up scheduling separately. Keep keys out of shell history.

## Archive bytes (KBAK1)

This is the existing Step 1 format; Step 3 does not change its bytes.

Plaintext is POSIX ustar → gzip (flate2 default compression, level 6) →
AES-256-GCM frames. Tar members are regular files: `keelson.db`,
`contract.yaml`, `files/*`, then `manifest.json`. Headers and member padding
are 512-byte aligned, and two zero blocks terminate tar. The JSON manifest
contains `app`, `version`, `created_at`, `record_count`, `file_count` and
`sha256` (member path → lowercase digest). Every member except the manifest
itself is hashed. Symlinks and unsafe paths are refused.

| Offset | Length | Meaning |
|---|---:|---|
| 0 | 5 | ASCII `KBAK1` |
| 5 | 8 | First 8 bytes of SHA-256 of the decoded 32-byte recovery key |
| 13 | 32 | Random salt, fresh for every archive |
| 45 | variable | Frames below |

Derive the 32-byte AES key with HKDF-SHA256: input key material = recovery
key, salt = header salt, info = ASCII `KBAK1 AES-256-GCM`. This salt/HKDF
extension to the original design prevents nonce reuse between archives
using the same recovery key.

Each frame is: 4-byte unsigned big-endian plaintext length, 1-byte final flag
(0 or 1), that many ciphertext bytes, then a 16-byte GCM tag. Non-final chunks
are exactly 1,048,576 bytes. The final chunk is shorter and may be empty.
Counter starts at zero. The 12-byte nonce is four zero bytes followed by the
8-byte unsigned big-endian counter. Associated data is the entire 45-byte
file header, the 8-byte big-endian counter, then the 5-byte frame header.
The file must end immediately after the authenticated final frame.

To open without Keelson: decode the recovery key, verify its id, derive the
AES key, authenticate each frame with its nonce/AAD, require a final frame
and EOF, then decompress gzip and read tar safely. Verify all manifest hashes
before using the data. Wrong keys, tampering, truncation, reordered chunks,
unsafe paths and duplicate members fail closed.

The operator's real R2 run and restore rehearsal remain release checks;
automated tests use folders and in-process HTTP fakes, never the network.
