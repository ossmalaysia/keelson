# Keelson as a Cloudflare Worker

The same Keelson logic, compiled from Rust to WebAssembly, running on
Cloudflare with no server or container of your own. The data lives in the
SQLite database built into a Cloudflare Durable Object.

**Status: deployed to a real Cloudflare account on 2026-11-28 and passed all 56
checks of `scripts/worker-smoke.py` against it** (first admin, CRM template,
rules, MCP, OAuth sign-in for AI clients, roles, change approval, rollback,
audit). It is still an early release; treat a production deployment as a trial.

## How it differs from the program

| | Program or container | Cloudflare Worker |
|---|---|---|
| Runs on | Your machine, a server, a container host | Cloudflare's network |
| Database | SQLite file or PostgreSQL | Durable Object SQLite (one per workspace, up to 10 GB) |
| Portal, REST, MCP, OAuth, roles, change approval | Yes | Yes, the same code |
| `keelson dev`, service mode, `keelson backup` | Yes | No. Develop locally with the program, then propose to the Worker |
| First admin | Free on the server itself; setup code from elsewhere | Always needs the setup code |
| Attachments | `files/` folder next to the database | R2 bucket bound as `FILES` (optional) |
| Idle cost | The server keeps running | Scales to zero |

One Durable Object is one workspace: a single, always-consistent instance, the
same model as the program with its SQLite file.

## Deploy from a release (no Rust needed)

You need a Cloudflare account and Node.js.

1. Download `keelson-worker.zip` (or `.tar.gz`) from the
   [latest release](https://github.com/ossmalaysia/keelson/releases/latest)
   and unpack it. It holds the built Worker and a `wrangler.toml`.
2. In that folder, sign in to Cloudflare:

   ```bash
   npx wrangler login
   ```

3. Choose the code that will be needed to create the admin account (any
   text) and store it as a secret. Type it at the prompt:

   ```bash
   npx wrangler secret put KEELSON_SETUP_CODE
   ```

   On Windows PowerShell 5.1, do not pipe the code into this command
   (`"code" | npx wrangler ...`): PowerShell adds an invisible byte-order mark.
   Keelson 0.0.2 and later ignore it, earlier versions reject the code.

4. Deploy:

   ```bash
   npx wrangler deploy
   ```

5. Set the public address in `wrangler.toml` so AI clients can sign in, and
   deploy again:

   ```toml
   [vars]
   KEELSON_PUBLIC_URL = "https://keelson.<your-subdomain>.workers.dev"
   ```

Open the address, create the admin with your setup code, and pick a template.

If you do not set `KEELSON_SETUP_CODE`, Keelson generates a code and writes it
to the Worker's log (`npx wrangler tail`).

## Build it yourself

You need Node.js and Rust.

```bash
rustup target add wasm32-unknown-unknown
cargo install worker-build --version 0.9.0 --locked
cd crates/keelson-worker
npx wrangler deploy
```

The repository's `wrangler.toml` runs `worker-build --release` before each
deploy or `wrangler dev`, so `worker-build` must be installed.

## Run it locally

```bash
npx wrangler dev
```

This runs the Worker in Cloudflare's own runtime on your machine, with a local
Durable Object database under `.wrangler/`. The setup code appears in the
terminal.

## Attachments

A `file` field stores its files in an R2 bucket. Where files go is a setting
of the Worker, not of the contract, so the same contract works on the program
and on the Worker. Without a bucket, file uploads and downloads answer
`501 files_not_configured`; everything else works.

```bash
npx wrangler r2 bucket create keelson-files
```

Then add to `wrangler.toml` and deploy again:

```toml
[[r2_buckets]]
binding = "FILES"
bucket_name = "keelson-files"
```

Each file is one object, named by its Keelson file id. Downloads are checked by
Keelson (the caller must be able to read the record and the field) and served
through the Worker; the bucket itself stays private. Uploads are capped at
10 MB; set `KEELSON_MAX_UPLOAD_MB` under `[vars]` to change it.

Assets and issued documents live in the same bucket. R2 is written after the
database has committed, so a write to R2 that fails cannot undo it; Keelson
repairs the database instead and logs `could not store object` in the
Worker's logs: an upload or a new asset version is removed and the request
answers `500 file_store_error`; an issued document is kept in its database
row, so the issue stands. An object deleted from the bucket by hand is
answered with `500 file_missing` (downloads, kept documents) or a
`render_failed` naming the asset. A document that embeds an asset or image
the Worker has not read yet is refused with `fetch_needed` before anything is
written, and the Worker fetches the bytes and runs it once more; it never
runs a request again that was not refused that way.

## Things to know

- **Plan.** Signing in hashes the password, which takes a few hundred
  milliseconds of processor time. In the 2026-11-28 test, creating the admin
  took 1.2 s including hashing and every sign-in worked. Whether the free
  Workers plan's processor-time limit allows this was not measured; if sign-in
  fails on the free plan, use the paid Workers plan.
- **Region.** A Durable Object is created near its first request and stays
  there. Cloudflare decides the location; you can hint a region but cannot pin
  the data to Malaysia. If residency is a requirement, use the program with a
  database in a region you choose.
- **Backups.** Use Cloudflare's point-in-time recovery for Durable Objects.
  There is no `keelson backup` here. Files in R2 are not covered by it.
- **Size.** The compiled Worker is about 1.4 MB (under 0.5 MB compressed).
- **Changing the app.** Develop against the program (`keelson dev`), then
  `keelson propose --url https://<worker address> --key <build key>`; an admin
  approves in the portal, exactly as with any other Keelson server.
- **D1.** This build uses Durable Object SQLite, not D1. D1 can only be called
  asynchronously, which would mean reworking every database call in the core.
