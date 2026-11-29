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

Stop the service, copy the whole data folder, start the service. For a copy
while running, use SQLite's own backup so the database is consistent:

```bash
sqlite3 /srv/keelson/keelson.db ".backup '/backups/keelson-$(date +%F).db'"
```

Copy `contract.yaml` alongside it. Restore by stopping the service and putting
both files back.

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

- Intended for a small team. Several threads answer requests (one per processor, up to 8; set `KEELSON_WORKERS` to change it), so a slow list does not hold up the rest. With SQLite, writes still go one at a time.
- SQLite on local disk. Keep the data folder off network drives.
- No automatic backups, no high availability.
