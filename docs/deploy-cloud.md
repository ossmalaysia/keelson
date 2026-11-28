# Deploying Keelson to a cloud server

Keelson is one program with one data folder, so the simplest reliable setup is
**one small server, the container image, and a Cloudflare Tunnel in front**.
No inbound ports are opened, TLS is handled by Cloudflare, and the data stays
on a disk you choose the region for.

## What any host must provide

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

- One instance, one request at a time: suited to a small team.
- No managed database option yet (PostgreSQL is not built), so there is no
  high availability; recovery is restoring a backup.
- No built-in scheduled backups: run the backup command from the server's
  scheduler.
