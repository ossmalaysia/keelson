# Keelson as a Cloudflare Worker

The same Keelson logic, compiled from Rust to WebAssembly, running on
Cloudflare with no server or container of your own. The data lives in the
SQLite database built into a Cloudflare Durable Object.

**Status: runs and passes its end-to-end test in Cloudflare's local runtime
(`wrangler dev`). It has not yet been deployed to a real Cloudflare account by
this project.** Treat the first real deployment as a trial.

## How it differs from the program

| | Program or container | Cloudflare Worker |
|---|---|---|
| Runs on | Your machine, a server, a container host | Cloudflare's network |
| Database | SQLite file or PostgreSQL | Durable Object SQLite (one per workspace, up to 10 GB) |
| Portal, REST, MCP, OAuth, roles, change approval | Yes | Yes, the same code |
| `keelson dev`, service mode, `keelson backup` | Yes | No. Develop locally with the program, then propose to the Worker |
| First admin | Free on the server itself; setup code from elsewhere | Always needs the setup code |
| Idle cost | The server keeps running | Scales to zero |

One Durable Object is one workspace: a single, always-consistent instance, the
same model as the program with its SQLite file.

## Deploy

You need a Cloudflare account, Node.js and Rust.

```bash
rustup target add wasm32-unknown-unknown
```

```bash
cargo install worker-build --version 0.9.0 --locked
```

```bash
cd crates/keelson-worker
```

Choose the code that will be needed to create the admin account, and store it
as a secret (any text; you type it once when you create the admin):

```bash
npx wrangler secret put KEELSON_SETUP_CODE
```

Deploy:

```bash
npx wrangler deploy
```

Then set the public address in `wrangler.toml` so AI clients can sign in, and
deploy again:

```toml
[vars]
KEELSON_PUBLIC_URL = "https://keelson.<your-subdomain>.workers.dev"
```

Open the address, create the admin with your setup code, and pick a template.

If you do not set `KEELSON_SETUP_CODE`, Keelson generates a code and writes it
to the Worker's log (`npx wrangler tail`).

## Run it locally

```bash
npx wrangler dev
```

This runs the Worker in Cloudflare's own runtime on your machine, with a local
Durable Object database under `.wrangler/`. The setup code appears in the
terminal.

## Things to know

- **Plan.** Signing in hashes the password, which takes a few hundred
  milliseconds of processor time. Cloudflare's free plan allows about 10 ms per
  request, so sign-in is expected to fail there; use the paid Workers plan.
  This has not been measured on Cloudflare itself.
- **Region.** A Durable Object is created near its first request and stays
  there. Cloudflare decides the location; you can hint a region but cannot pin
  the data to Malaysia. If residency is a requirement, use the program with a
  database in a region you choose.
- **Backups.** Use Cloudflare's point-in-time recovery for Durable Objects.
  There is no `keelson backup` here.
- **Size.** The compiled Worker is about 1.4 MB (under 0.5 MB compressed).
- **Changing the app.** Develop against the program (`keelson dev`), then
  `keelson propose --url https://<worker address> --key <build key>`; an admin
  approves in the portal, exactly as with any other Keelson server.
- **D1.** This build uses Durable Object SQLite, not D1. D1 can only be called
  asynchronously, which would mean reworking every database call in the core.
