# Operating Keelson

## Where the data lives

One folder holds everything for a workspace:

| File | What |
|---|---|
| `contract.yaml` | The live contract |
| `keelson.db` (+ `-wal`, `-shm`) | All records, accounts, keys, audit log, contract versions |
| `keelson-setup-code.txt` | Present only until the admin account exists |

## Run as a service

Needs administrator rights: `sudo` on Linux and macOS, an elevated terminal on Windows.

```bash
keelson service install --dir /srv/keelson --port 8080 --public-url https://keelson.example.com
```

| Option | Default | Meaning |
|---|---|---|
| `--dir` | current folder | Data folder (created if missing) |
| `--port` | `8080` | Port on the local machine |
| `--host` | `127.0.0.1` | Address to listen on; keep the default behind a tunnel |
| `--public-url` | none | Public address, used for AI client sign-in |
| `--name` | `keelson` | Service name, to run more than one workspace |

```bash
keelson service status
```

`keelson service stop`, `start` and `uninstall` take the same `--name`.
Uninstalling leaves the data folder untouched.

| System | How it is registered | Logs |
|---|---|---|
| Linux | systemd unit `/etc/systemd/system/<name>.service`, runs as the user who ran `sudo` | `journalctl -u <name>` |
| macOS | launchd daemon `/Library/LaunchDaemons/com.keelson.<name>.plist`, runs as the user who ran `sudo` | `keelson.log` in the data folder |
| Windows | Windows service `<name>`, automatic start, runs as Local System | none yet |

The program must stay where it was when you installed the service. To
upgrade: stop the service, replace the program file, start the service.

### First admin on a service

Open `http://localhost:<port>` on the server itself and create the admin. From
another machine you also need the code in `keelson-setup-code.txt` in the data
folder.

## Backup

Before real data goes in, open **Settings → Backups**. Choose R2, an
S3-compatible store, or a folder on another disk or network mount. Set the
daily time (UTC) and retention, save, and store the recovery key in a password
manager. Use **Check connection**, then **Back up now**. Review last success
and admin notifications. `keelson serve` checks the schedule each minute and
catches up after downtime.

`keelson backup --out <new folder>` still makes a consistent unencrypted local
copy. `keelson backup --to settings` runs the saved encrypted backup settings.
Restore with `keelson restore <file> --key <recovery key> --out <new folder>`.
Never restore over the running app. See [Backups](backups.md) for setup, REST,
MCP, key rotation, the file format and recovery instructions.

## Connectors

An entity can be filled from an outside source, such as a Microsoft 365 mailbox. Its
connection settings are private files beside the database (`connectors/`, mode 0600, never in
the contract or git); set them up in Settings > Connectors. See [Connectors](connectors.md).

## Recovery

Run these on the server, as the user that owns the data folder, with `--db`
pointing at its `keelson.db`.

| Problem | Command |
|---|---|
| Admin forgot the password | `keelson user reset-password --name <admin> --db <path>` |
| No admin can sign in | `keelson user add --name <new> --role owner --db <path>` |
| A change broke something | Contract page → Versions → *Roll back to this* |
| See who has access | `keelson user list --db <path>`, `keelson key list --db <path>` |

## Limits to plan around

- Intended for a small team. Several threads answer requests (one per processor, up to 8; set `KEELSON_WORKERS` to change it), so a slow list does not hold up the rest. Changes are saved one at a time.
- SQLite on local disk. Keep the data folder off network drives.
- Scheduled backups need a running native server; there is no high availability.
