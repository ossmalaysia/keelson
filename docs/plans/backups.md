# Plan: backups to a storage provider (built into Keelson)

Status: design agreed 2026-12-03; build in three steps (section 6).

## 1. Why

A Keelson app's data lives in one database file and a files folder on one machine. `keelson backup --out <folder>` makes a consistent copy, but only on that machine, and only when someone runs it. If the disk dies, the data is gone. Every business needs scheduled, encrypted, off-machine copies, and needs to restore one without help. This is generic: nothing here is about one app.

## 2. Goals, non-goals

Goals:
- Scheduled backups (daily at a set time) and "Back up now", to a chosen provider.
- Providers:
  - **Cloudflare R2**, with a guided setup: create a token, pick or create a bucket.
  - **Any S3-compatible store**: AWS S3, Backblaze B2, Wasabi, MinIO (endpoint, region, key, secret, bucket).
  - **A local or network folder.**
- Every archive encrypted on the machine before it leaves (AES-256-GCM), with a **recovery key** shown once.
- Retention: keep the last N backups (default 30); older ones are deleted at the provider.
- Restore to a **new** folder, never over the running app.
- Status the operator can see: last success, size, next run, last error; an in-app notification to admins when a backup fails.
- The same everywhere (the UI is one client): built-in UI (Settings → Backups), REST, MCP, CLI.

Non-goals:
- Point-in-time recovery or continuous replication.
- Backing up a PostgreSQL database: it is out of scope, since the database's own tools do that better. Say so in the UI when the app runs on PostgreSQL.
- The Cloudflare Worker deployment: it has no long-running scheduler or local files. Say so.

Anti-goals (a failure even if it works):
- A secret (token, key, recovery key) appears in a log, a REST/MCP response after setup, the contract or git.
- A restore that can overwrite live data.
- A backup that silently stops: a missed or failed run must be visible.

## 3. Constraints

- One binary, no new services. Settings and secrets are saved on the machine under the data folder, mode 0600, as remote access does (`data/remote-access/`). Backups use `data/backups/settings.json`.
- Existing dependencies (`ureq`, `ring`, `sha2`, `rustls`). Allowed: one small pure-Rust compression crate (`flate2` with the `rust_backend`). Not allowed: AWS SDKs or other heavy dependencies. S3 requests are signed with SigV4 by hand (a small module with test vectors).
- Changing backup settings needs the owner (admin) scope, like remote access. Reading status needs build scope or owner. Restore is CLI only: it writes files on the machine.

## 4. Approaches considered

- **Cloudflare sign-in for bucket access:** not possible when this was designed: `cloudflared login` only issues a tunnel certificate, and Cloudflare's OAuth was limited to its own tools. Cloudflare opened OAuth to third-party clients on 2026-06-03; a sign-in option is now on the roadmap (item 17). **Chosen for this build: a guided API token.**
  1. "Connect Cloudflare" opens the dashboard's create-token page with R2 edit pre-selected.
  2. The person pastes the token.
  3. Keelson verifies it (`GET /user/tokens/verify`), lists accounts and buckets, and creates a bucket if asked.
  4. It derives the R2 S3 credentials from the token: access key id = token id; secret = SHA-256 (hex) of the token value. This is Cloudflare's documented derivation.
  The builder confirms the pre-fill URL parameters and the derivation against current Cloudflare docs.
- **Upload the backup folder file by file vs one archive:** one archive per backup (a tar, gzip-compressed, then encrypted). It is atomic (one object), easy to list and delete, and a standard tar after decryption.
- **Encryption: none, provider-side, or client-side:** client-side, with a key only the operator holds. The bucket alone cannot reveal customer data.

## 5. Design

**Archive.**
- Name: `keelson-<app>-<UTC yyyymmdd-hhmmss>.kbak`.
- Contents:
  - the `keelson backup` output: database, contract, files
  - a `manifest.json` with the app, Keelson version, created_at, record count, file count and sha256 of each member
- Format: tar → gzip → encrypted stream.
- Encryption file format:
  - header: magic `KBAK1`, a key id (first 8 bytes of SHA-256 of the key)
  - body: the plaintext in 1 MiB chunks, each sealed with AES-256-GCM; the nonce is the chunk counter, and the last chunk has a final flag in the associated data (so truncation is detected)
- Documented in `docs/backups.md`, so a backup can be opened without Keelson if need be. Provide `keelson backup decrypt`.

**Recovery key.**
- 32 random bytes, shown once as `KBK1-` + base32 in groups of 4.
- Saved in the settings file so scheduled runs can encrypt.
- Shown once, at setup, with a "Copy" button and the warning: "Without this key no one can open a backup. Store it in your password manager."
- Can be rotated: a new key applies to new backups; old backups still need the old key.

**Providers** (one Rust trait: `put`, `list`, `get`, `delete`, `check`):
- `r2`: token, account id, bucket. The endpoint is `https://<account>.r2.cloudflarestorage.com`, region `auto`. Bucket list and create go through the Cloudflare API.
- `s3`: endpoint, region, bucket, access key, secret, path-style flag.
- `folder`: a path.
- `check` writes, reads and deletes a small test object, and reports what failed in plain words.
- Uploads over 64 MiB use multipart upload.

**Schedule and retention.**
- A background thread in `keelson serve` checks once a minute: run when today's time has passed and there is no success yet today. A missed run (the machine was off) runs at the next start.
- One run at a time.
- After a successful upload, list the provider's `keelson-<app>-*.kbak` objects and delete all but the newest N. Never delete when the upload failed.

**Status and notifications.**
- `data/backups/status.json`:
  - last attempt, last success, last error
  - size, duration, next run
  - the last N runs
- A failed run notifies admins in the app, using the existing notifications. The first success after failures notifies too.

**Surfaces.**
- REST:
  - `GET /api/v1/backups` (status, settings without secrets, the list of backups at the provider)
  - `PUT /api/v1/backups/settings`
  - `POST /api/v1/backups/run`
  - `POST /api/v1/backups/check`
  - R2 helper routes: verify a token, list buckets, create a bucket
- MCP: `backup_status`, `backup_now`.
- UI: Settings → Backups, built from the design-system components (cards, fields, banners, tables):
  - "Connect Cloudflare" flow, S3 and folder forms
  - schedule and retention
  - recovery key dialog
  - "Back up now", "Check connection"
  - the list of backups at the provider with size and date
- CLI:
  - `keelson backup --to settings` (one run with the saved settings), `keelson backup --to folder:/path`
  - `keelson backup list`
  - `keelson backup decrypt <file> --key <recovery key> --out <folder>`
  - `keelson restore <name|file> --key … --out <new folder>`: refuses an existing non-empty folder; prints how to switch the app to the restored folder.
- Docs:
  - `docs/backups.md`
  - the build skill's operations section: set up backups before real data goes in; store the recovery key
  - `docs/operations.md`

## 6. Build steps (each with tests, one at a time)

1. **Archive, encryption, folder provider, CLI:**
   - tar + gzip + KBAK1 encryption and decryption
   - recovery key generation and parsing
   - `folder` provider, retention
   - `keelson backup --to folder:…`, `list`, `decrypt`, `restore`
   - Tests: round trip; a wrong key fails; truncated or tampered chunks are refused; retention keeps N; restore refuses a non-empty folder.
2. **S3 and R2 providers:**
   - SigV4 signing (AWS test vectors)
   - put/list/get/delete, multipart
   - Cloudflare token verify, accounts and buckets list/create, the R2 credential derivation
   - Tests against a local S3-compatible fake (an in-process HTTP stub in tests; no network). Cloudflare is never called in tests.
3. **Server, surfaces, docs:**
   - settings and status files
   - scheduler thread
   - REST, MCP, the Settings → Backups page
   - failure notifications
   - docs and skill
   - Tests: scope checks; secrets never returned; a failed run is recorded and notifies; the schedule fires once per day and after a missed day.

Then a real run against Cloudflare R2 with the operator's token (done by the operator), a restore rehearsal into a scratch folder, and a review before release.

## 7. Left to the builder

Exact module layout; the UI copy (plain, short); the archive's internal paths; the `flate2` compression level.
