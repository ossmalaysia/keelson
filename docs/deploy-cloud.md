# Deploying Keelson to the cloud

You choose two things: **where the data lives** and **where the program runs**.

| Database | What it is | Program needs |
|---|---|---|
| **SQLite** (default) | One file beside the program | A persistent disk and exactly one instance |
| **PostgreSQL** | Supabase, Render PostgreSQL, Neon, or your own | Nothing: no disk, and it can be replaced or restarted freely |

- Start with SQLite on one small server if you want the fewest moving parts.
- Choose PostgreSQL if you want managed backups, a host without persistent
  disks, or your data in a database service you already use.

The choice is one setting. Everything else (contract, rules, roles, API, MCP)
behaves the same; the same end-to-end test suite runs against both.

## PostgreSQL

Give Keelson the connection string and it uses PostgreSQL instead of a file:

```bash
keelson serve --database-url "postgres://user:password@host:5432/dbname"
```

or set `KEELSON_DATABASE_URL` (or `DATABASE_URL`). Keelson creates its own
tables in that database. Use a database dedicated to Keelson.

**The database is the source of truth.** It holds the records, accounts, audit
log and every version of the contract, so a server with an empty disk comes
back with the same app. Several instances may share one database: sessions are
shared and each follows a change approved on another.

### Supabase

In the Supabase dashboard open **Connect** and copy a connection string
([Supabase: connecting to Postgres](https://supabase.com/docs/guides/database/connecting-to-postgres)):

| String | Use it? |
|---|---|
| **Session pooler** (`...pooler.supabase.com:5432`) | Yes. Works from IPv4-only hosts. |
| **Direct connection** (`db.<project>.supabase.co:5432`) | Yes, if your host has IPv6 or you have Supabase's IPv4 add-on. |
| **Transaction pooler** (port `6543`) | **No.** It does not support prepared statements, which Keelson uses. |

### Render PostgreSQL

Create a PostgreSQL database in Render and use its **internal** connection
string when Keelson also runs on Render, or the **external** one from
elsewhere. [`render.yaml`](../render.yaml) in this repository is a Blueprint
that creates both the web service and the database; it has not yet been
deployed for real by this project.

### Connection security

Keelson follows the standard `sslmode` setting in the connection string and
prints which mode is in effect when it starts.

| `sslmode` | Encrypted | Server identity checked | Notes |
|---|---|---|---|
| (not set), `prefer` | If the server offers it | No | Same default as `psql` |
| `require` | Always | No | Render requires TLS for external connections |
| `verify-full` | Always | Yes | Recommended across the public internet |
| `disable` | No | No | Private networks only |

For `verify-full`, providers that sign with their own authority (Supabase
does) need their root certificate: download it from the provider and set
`KEELSON_DB_CA_FILE=/path/to/root.crt`.

### Backups with PostgreSQL

Use your provider's backups or `pg_dump`. `keelson backup` is for SQLite.

### Moving from SQLite to PostgreSQL

There is no migration tool yet. A new PostgreSQL workspace starts empty;
re-create it with `keelson propose` for the contract and the REST API for the
records.

## SQLite on one server

One small server, the container image, and a Cloudflare Tunnel in front. No
inbound ports are opened, TLS is handled by Cloudflare, and the data stays on a
disk you choose the region for.

## What a host must provide for SQLite

| Need | Why |
|---|---|
| A **persistent disk** mounted at `/data` | The database and contract live there. Without it, a restart loses everything. |
| **Exactly one instance** | The database is SQLite on local disk. Two instances would each have their own data. |
| **Always on** (no scale-to-zero) | Sessions and the database are local to the instance. |
| HTTPS in front | Sign-in cookies and AI client sign-in require it. A tunnel or the platform's proxy provides it. |

This rules out serverless platforms that start several copies or stop idle
ones. It fits a virtual machine, or a container platform that offers a
persistent volume and a fixed single instance.

**Data residency.** Pick the provider region where the disk lives. If your data
must stay in Malaysia, choose a provider with a Malaysia region and confirm it
with them; the Cloudflare Tunnel only carries traffic, it does not store your
records.

## Recommended: one server with Docker and a Cloudflare Tunnel

1. On the server, install Docker, then fetch the compose file:

   ```bash
   curl -fsSLO https://raw.githubusercontent.com/ossmalaysia/keelson/main/docker-compose.yml
   ```

2. In the Cloudflare dashboard create a tunnel with a public hostname pointing
   at `http://keelson:8080`, and copy its token
   (see [deploy-cloudflare.md](deploy-cloudflare.md) for the tunnel steps).

3. Beside the compose file, create `.env`:

   ```bash
   KEELSON_PUBLIC_URL=https://keelson.example.com
   TUNNEL_TOKEN=<the tunnel token>
   ```

4. Start Keelson first, without the tunnel:

   ```bash
   docker compose up -d
   ```

5. Read the setup code, then create the admin account. From the server itself
   open `http://localhost:8080` (or use an SSH port forward) and enter the code:

   ```bash
   docker compose logs keelson
   ```

6. Only then publish it:

   ```bash
   docker compose --profile tunnel up -d
   ```

Creating the admin before the tunnel is up means nobody else can reach the
sign-up page first. The setup code is a second safeguard, not a substitute.

## Without Docker

Install the program and run it as a service on the server, then point a
tunnel at it. See [operations.md](operations.md).

```bash
curl -fsSL https://raw.githubusercontent.com/ossmalaysia/keelson/main/install.sh | sh
```

```bash
sudo keelson service install --dir /srv/keelson --public-url https://keelson.example.com
```

## Configuration

Flags win; these environment variables are the fallback.

| Variable | Flag | Default | Meaning |
|---|---|---|---|
| `KEELSON_DATA_DIR` | `--contract`, `--db` | current folder (`/data` in the image) | Folder holding `contract.yaml` and `keelson.db` |
| `KEELSON_HOST` | `--host` | `127.0.0.1` (`0.0.0.0` in the image) | Address to listen on |
| `KEELSON_PORT` or `PORT` | `--port` | `8080` | Port |
| `KEELSON_PUBLIC_URL` | `--public-url` | none | Public https address; required for AI client sign-in |
| `KEELSON_DATABASE_URL` or `DATABASE_URL` | `--database-url` | none (SQLite) | PostgreSQL connection string (an explicit `--db` or `--database-url` flag wins over it) |
| `KEELSON_DB_CA_FILE` | | none | Extra root certificate for `sslmode=verify-full` |

`GET /healthz` returns `200` when the server and its database are up. It needs
no sign-in and reveals no data.

## Backups

`keelson backup` writes a consistent copy of the database and the contract
while the server keeps running.

```bash
docker compose exec keelson keelson backup --out /data/backups/2026-11-28
```

Copy that folder off the server (object storage, another machine). A backup
that stays on the same disk does not protect against losing the disk. To
restore: stop Keelson, put `keelson.db` and `contract.yaml` back in the data
folder, start it.

## Upgrading

```bash
docker compose pull && docker compose up -d
```

Take a backup first. The data folder is untouched by an upgrade.

## Limits

- One instance: suited to a small team. Several threads answer requests (one per processor, up to 8; set `KEELSON_WORKERS` to change it), so a slow list does not hold up the rest. Changes are saved one at a time.
- With SQLite there is no high availability; recovery is restoring a backup.
- With PostgreSQL each request thread has its own connection, and every
  request makes a few round trips to the database: keep the two in the same
  region.
- No tool yet to move an existing SQLite workspace into PostgreSQL.
- No built-in scheduled backups: run the backup command from the server's
  scheduler.
