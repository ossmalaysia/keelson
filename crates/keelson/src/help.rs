//! Help text. `keelson --help`, `keelson help <command>` and
//! `keelson <command> --help` print it and do nothing else: no server starts,
//! no database or file is created.

pub const OVERVIEW: &str = "\
Keelson: the backend for business apps, driven by one file (contract.yaml).

Building with an AI coding tool (Codex, Gemini CLI, Claude Code, Cursor,
Copilot or another)? Run this first, in the project folder, so the AI knows the
whole workflow:
  keelson skills install

Start
  keelson dev [--template crm|empty]    local build-and-test server, reloads contract.yaml on save
  keelson serve                         the real server (admin account, sign-in, approvals)
  keelson templates                     list the starter templates
  keelson init --template crm [dir]     write a starter contract.yaml
  keelson validate [contract.yaml]      check a contract without starting anything

People and keys (work on the database file, with or without the server running)
  keelson user add --name ali --roles technician
  keelson user list | set-roles | reset-password | remove
  keelson key create --name web --scope use --roles manager

Change a live app
  keelson pull | diff | propose --url <server> --key <build key>

Run and maintain
  keelson service install|start|stop|status|uninstall
  keelson backup --out <new folder>
  keelson backup --to settings [--db keelson.db] [--contract contract.yaml]\nkeelson backup --to folder:<path> [--key <recovery key>] [--keep 30]
  keelson backup list --to folder:<path>
  keelson restore <file|name> --key <recovery key> --out <new folder>
  keelson import <records.jsonl>        load records from another system (ids, states, numbers kept)
  keelson automation run-existing <name>   run a `created` automation once on the records made before it
  keelson automation try <name> <id>       what an automation would do to one record (nothing is saved)
  keelson test [files or folders]          run the contract tests (tests/*.yaml beside the contract)
  keelson connector ingest <Entity> <changes.json>   apply changes to an entity a connector fills
  keelson connector status | sync <Entity>           connector status (no secrets); run one sync now
  keelson connector connect <Entity> [--mailbox <address>]   sign in with Microsoft (a code to type), choose mailboxes

Move an existing app onto Keelson (read-only on the old system)
  keelson source inspect <source>       tables, columns, keys, values of the old database or CSV folder
  keelson import --from <source> --map map.yaml [--dry-run]   load it through a map
  keelson import --verify --from <source> --map map.yaml      compare source and Keelson: PASS/FAIL
  keelson export --out <folder>         every record as an import file (+ files): round-trips through import
  keelson asset put <name> <file>       upload a logo, stamp or font for documents (no server needed)
  keelson remote-access status | quick | named --hostname <h> | token | off
                                        reach this server from outside (Cloudflare Tunnel)
  keelson update [--check]
  keelson mcp                           MCP over stdio, for AI clients on this machine
  keelson skills install | print        the guides for AI coding tools (AGENTS.md, GEMINI.md, skills, rules)

Details for any command:  keelson help <command>   or   keelson <command> --help
Docs: https://github.com/ossmalaysia/keelson";

pub fn command(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "dev" => "\
keelson dev [--template crm|empty] [--contract contract.yaml] [--db keelson-dev.db] [--port 8080]

The local build-and-test server. Creates contract.yaml from the template if
there is none (an existing one is never overwritten), stores data in
keelson-dev.db, and reloads the contract every time the file is saved.
Requests from this machine need no sign-in. Not for real data.

Check the contract loaded after each edit:
  curl -s http://localhost:8080/api/v1/dev/status",
        "serve" => "\
keelson serve [--production] [--contract contract.yaml] [--db keelson.db | --database-url postgres://...]
              [--host 127.0.0.1] [--port 8080] [--public-url https://...]
              [--trust-proxy] [--tunnel quick|<token>] [--cloudflared <path>]

The real server: people sign in, roles apply, contract changes need approval.
Your front-end is a separate app that calls this server's API.

  --production      deliver connector email to its intended recipients
                    otherwise use KEELSON_SEND_REDIRECT as the only recipient
  --host 0.0.0.0    accept connections from other devices on the network
  --public-url      the https address people use, when behind a proxy or tunnel
  --trust-proxy     a tunnel or proxy on this machine names the client: take its
                    address from Cf-Connecting-Ip / X-Forwarded-For (only for
                    connections from 127.0.0.1), for the audit log and sign-in brake
  --tunnel quick    also run cloudflared: a temporary https://*.trycloudflare.com
                    address, printed when ready (testing only)
  --tunnel <token>  also run cloudflared for a named tunnel made in the Cloudflare
                    dashboard (point its route at http://127.0.0.1:<port>)
                    A tunnel implies --trust-proxy and is never on unless asked for.
  --cloudflared     where cloudflared is, if not on PATH
Without --tunnel / KEELSON_TUNNEL, the server follows the saved remote-access
settings (Settings > Remote access on this machine, or `keelson remote-access`),
starting, stopping or replacing cloudflared without a restart. With either, those
settings are not used. See docs/remote-access.md.

The first admin account: create it with  keelson user add --name <you> --role owner
(no browser needed), or open http://localhost:8080 on this machine.
Environment instead of flags: KEELSON_DATA_DIR, KEELSON_HOST, KEELSON_PORT or PORT,
KEELSON_PUBLIC_URL, KEELSON_DATABASE_URL, KEELSON_TRUST_PROXY=1, KEELSON_TUNNEL,
KEELSON_CLOUDFLARED. Also KEELSON_WORKERS (request threads,
default one per processor up to 8) and KEELSON_MAX_UPLOAD_MB (default 10).",
        "remote-access" => "\
keelson remote-access status [--json]
keelson remote-access quick
keelson remote-access login
keelson remote-access named --hostname crm.example.com [--name keelson] [--port 8080]
keelson remote-access token [--hostname crm.example.com]
keelson remote-access off
  (all take --db keelson.db / --contract, or KEELSON_DATA_DIR, to find the data folder,
   and --cloudflared <path> / KEELSON_CLOUDFLARED for login and named)

How this server is reached from outside, through a Cloudflare Tunnel run by
`keelson serve`. Run it on the computer running Keelson: it changes the
settings file in the data folder (remote-access/remote-access.json, readable by its owner
only), which a running server picks up within seconds and a stopped one uses
when it starts. The same as Settings > Remote access in the UI, which only an
admin on this computer can change.

  status   mode, address, whether cloudflared is connected, what set it up
  quick    a temporary https://*.trycloudflare.com address (changes on restart)
  login    sign in to Cloudflare: prints an approval link to open in a browser,
           waits for it, then lists the domains you can use. cloudflared runs
           in a folder of its own: your ~/.cloudflared is never touched.
  named    your own address: makes a tunnel (default name keelson), points the
           address at this server and adds its DNS record, then connects. Signs
           in first if needed. An address that already has a DNS record this
           server did not make is left unchanged and refused.
  token    a tunnel made in the Cloudflare dashboard: the token is read from
           KEELSON_TUNNEL_TOKEN or standard input, never the command line
  off      stop the tunnel (the tunnel and DNS record stay in Cloudflare)

A server started with --tunnel or KEELSON_TUNNEL ignores these settings; the
command refuses changes while such a server runs. See docs/remote-access.md.",
        "user" => "\
keelson user add --name <name> [--roles r1,r2] [--role use|build|owner] [--password <pw>] [--db keelson.db]
keelson user list
keelson user set-roles --name <name> --roles r1,r2
keelson user reset-password --name <name> [--password <pw>]
keelson user remove --name <name>

Works directly on the database file, with or without the server running.
Without --password a temporary password is generated and printed.

Two different things:
  --roles   the app's roles from contract.yaml (e.g. technician, manager):
            what records and fields the person sees
  --role    Keelson access: use (work with records, the default),
            build (also propose contract changes) or owner (admin: approves
            changes, manages people, sees everything)

Examples:
  keelson user add --name admin --role owner
  keelson user add --name ali --roles technician
  keelson user add --name siti --roles manager --password 'Strong-pass-1'",
        "key" => "\
keelson key create --name <name> [--scope use|build|owner] [--roles r1,r2] [--db keelson.db]
keelson key list
keelson key revoke <name>

An API key acts as a key, not a person: rules such as owner == user.name
cannot apply to it. For an app where each person sees their own records,
sign the people in instead (see keelson skills print).",
        "init" => "\
keelson init [--template crm] [dir]

Writes <dir>/contract.yaml from a template. See  keelson templates.",
        "templates" => "keelson templates\n\nLists the starter templates for  keelson init  and  keelson dev --template.",
        "validate" => "\
keelson validate [contract.yaml]

Checks the contract (syntax, field types, expressions, roles) and prints
every problem. Starts nothing and writes nothing.",
        "skills" => "\
keelson skills install [--for all|agents|gemini|claude|cursor] [project dir]
keelson skills print [keelson|port]

install writes the Keelson guides (how to build or change an app, and how to
port an existing app and its data) where AI coding tools read them:
  agents   AGENTS.md (Codex, Cursor, Copilot and others) + .keelson/guides/
  gemini   GEMINI.md + .keelson/guides/
  claude   .claude/skills/keelson/ and .claude/skills/keelson-port/ (Claude Code)
  cursor   .cursor/rules/keelson.mdc and keelson-port.mdc
The default is all: one folder may be opened by any of them. AGENTS.md and
GEMINI.md get a short Keelson section between keelson:begin/end markers that
points at the guides; the rest of those files is never changed, and running
install again replaces only that section. --for takes a comma-separated list.

print writes a guide to stdout, for any other tool or a chat. A connected
Keelson server serves the same guides over MCP: keelson://skills/keelson,
keelson://skills/port, and keelson://app/guide for the app itself.",
        "claude-skill" => "keelson claude-skill [project dir]\n\nThe older name for  keelson skills install --for claude : writes the Keelson guides as Claude Code skills. See  keelson help skills.",
        "pull" => "keelson pull --url <server> --key <build key> [--contract contract.yaml] [--force]\n\nWrites the live server's contract to contract.yaml, to start a change from what is really running.",
        "diff" => "keelson diff --url <server> --key <build key> [--contract contract.yaml]\n\nShows what the local contract would change on the server, and the effect on its data. Stores nothing.",
        "propose" => "keelson propose --url <server> --key <build key> --summary \"what and why\" [--contract contract.yaml]\n\nSubmits the local contract to the server; an admin approves it there.",
        "service" => "\
keelson service install|start|stop|status|uninstall [--name keelson] [serve options]

Runs  keelson serve  as a background service that starts with the computer
(Windows service, systemd user service or launchd agent).",
        "restore" => "keelson restore <file|name> --key <recovery key> --out <new folder> [--to folder:<path>|s3|r2] [provider options]\n\nProvider options are listed in keelson help backup. Refuses non-empty folders. Stop the old server, then use --db and --contract to serve the restored folder.",
        "backup" => "keelson backup --out <new folder> [--db keelson.db] [--contract contract.yaml]\n\nA consistent copy of the database and the contract, plus the uploaded files (the files folder beside the database), while the server keeps running.\n\nkeelson backup --to settings [--db keelson.db] [--contract contract.yaml]\nkeelson backup --to folder:<path> [--key <recovery key>] [--keep 30]\nkeelson backup list --to folder:<path>\nkeelson backup decrypt <file> --key <recovery key> --out <new folder>\n\nkeelson backup --to s3 --endpoint <origin> --region <region> --bucket <bucket> [--path-style]\nkeelson backup --to r2 --account <account id> --bucket <bucket>\nkeelson backup check --to <provider> [provider options]\nkeelson backup r2 token-url|verify|accounts\nkeelson backup r2 buckets --account <account id>\nkeelson backup r2 create-bucket --account <account id> --bucket <bucket>\n\nS3 reads AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY from the environment. R2 reads CLOUDFLARE_API_TOKEN (a user token with R2 edit and Account Settings read). token-url prints the dashboard pre-fill link. S3 defaults to virtual-host addressing; use --path-style for MinIO and similar stores. list and restore by name accept the same provider options. All providers use encrypted archives. Without --key a new recovery key is shown once; store it in your password manager. --keep retains the newest N archives for this app after a successful copy. decrypt opens and verifies the archive into a new or empty folder. Set up Settings > Backups first, and keep the recovery key. keelson backup --to settings runs the saved provider, key and retention; keelson backup list and keelson backup check default to saved settings. Daily schedules run in keelson serve, at the selected UTC time. See docs/backups.md.",
        "update" => "\
keelson update [--check] [--version v0.0.5]

Replaces this program with the latest release (or the one given), after
checking its checksum. --check only says whether a new version exists.
Data and the contract are unchanged. Restart Keelson afterwards.",
        "asset" => "\
keelson asset put <name> <file> [--contract contract.yaml] [--db keelson.db | --database-url URL]
keelson asset list [--contract contract.yaml] [--db keelson.db | --database-url URL]

Uploads a new version of an asset the contract declares under `assets`
(logo, stamp, font), the same as Build → Assets, from the machine that holds
the database: no server or browser needed, so a fresh install or an import
can produce documents straight away. The image or font is checked from its
bytes; every upload is a new version and is audited. `list` shows which
declared assets are still missing.",
        "connector" => "\
keelson connector ingest <Entity> <changes.json> [--contract contract.yaml] [--db keelson.db | --database-url postgres://...]
keelson connector status [--contract contract.yaml] [--db keelson.db]
keelson connector sync <Entity> [--contract contract.yaml] [--db keelson.db]
keelson connector connect <Entity> [--admin] [--mailbox <address>]... [--contract contract.yaml] [--db keelson.db]
keelson connector disconnect <Entity> [--contract contract.yaml] [--db keelson.db]

status shows each entity a connector fills: whether it syncs here, its
settings without secrets, the last run, totals, failed items and the next
run. connect signs in with Microsoft: it prints an address and a code; open the
address on any device, type the code and sign in as an account that can open
the mailbox. No secret is needed. It then saves the mailboxes given with
--mailbox (each is checked first), or lists the ones this account can choose
(its own, its Microsoft 365 groups; shared mailboxes are typed). A group
mailbox needs an administrator's sign-in once: --admin. disconnect forgets
the sign-in; records are kept.
sync runs one sync now with the saved settings (refused while another
runs, or when it is off or has no start date). Settings are kept in
<data dir>/connectors/<Entity>.json (mode 0600) and changed in Settings >
Connectors or with PUT /api/v1/connectors/<Entity>/settings.


Applies a file of changes to an entity filled by a connector (`source:` in the
contract), exactly as its connector would: as the app itself, through the
normal write path, one item at a time. The file is a list of changes:
  {\"id\": \"<provider id>\", \"facts\": {\"subject\": \"...\", ...}}   new or changed item
  {\"id\": \"<provider id>\", \"removed\": true}                      removed at the source
An item seen before updates only the fields whose fact changed (none: nothing
is written); a fact left out leaves its field as it is. A removed item is kept
and flagged. A file fact is {\"name\", \"mime\", \"data\": base64} or
{\"path\": <file next to the changes file>}. An item that fails is reported and
tried again the next time it is ingested; the others are applied.",
        "import" => "\
keelson import [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] <records.jsonl>
               [--files-dir <dir>] [--dry-run] [--replace] [--lenient] [--check-refs] [--actor <name>]

Loads records from another system, one JSON object per line:
  {\"entity\":\"Customer\",\"id\":\"...\",\"created_at\":\"...\",\"updated_at\":\"...\",\"data\":{...}}
Ids, timestamps, versions, lifecycle states and numbers are kept as given; no
rules or automations run. All or nothing, in one transaction. Afterwards each
numbering series carries on after the highest imported number.
A document already issued in the old system is kept as final (no DRAFT
banner) with \"documents\": {\"quotation\": {\"final\": true, \"file\": \"<path>\"}}
(the archived PDF), {\"field\": \"<file field>\"}, or {} to draw it at import.
A line with \"merge\": true changes a record that is there: only the fields in
its data are set (the rest stay), the version goes up by one (docs/import.md).

  --files-dir   folder that file fields' {\"file\": \"<path>\"} are relative to
  --dry-run     check everything and print the counts; write nothing
  --replace     overwrite records whose id already exists
  --lenient     drop unknown fields (and skip unknown entities) with a warning
  --check-refs  list ref values that point at no record
  --actor       the name the audit log gives the import's writes (default local)

From another app's database or CSV files, through a map (docs/migrate.md):
keelson import --from <postgres://... | env:NAME | file.sqlite | csv-folder> --map map.yaml
               [--also extra.jsonl] [--files-dir <dir>] [--dry-run] [--replace] [--check-refs] [--json]
The map is checked against the contract and the source before any row is
read; the source is only read. --also adds records a custom step wrote (JSON
Lines) to the same transaction; a line with \"merge\": true adds fields to the
record the map makes with that entity and id (\"override\": [field, ...] to
change a mapped value). --json prints the outcome as JSON.

keelson import --verify --from <source> --map map.yaml [--also ...] [--all | --sample N] [--json]
compares the source with Keelson: counts and ids per entity, every mapped
field of a sample of rows (--all: every row), files by checksum, and the
map's verify: totals. --also records are compared with their source row on
the fields the map defines; what only the custom step vouches for is counted.
PASS or FAIL (exit code 1), as markdown or JSON.

Details: docs/import.md, docs/migrate.md",
        "source" => "\
keelson source inspect <postgres://... | env:NAME | file.sqlite | csv-folder> [--json] [--no-samples]

Shows what is in the system being moved off: tables, columns with their types
and nullability, primary and foreign keys, enum types and their values, row
counts, and for text columns whose values repeat (statuses, types) the
distinct values with their counts. --json prints it all as one JSON document,
the starting point for writing the contract and the map. --no-samples leaves
the values out.

The source is opened read-only and never written: PostgreSQL in a READ ONLY
transaction the server confirms, SQLite read-only, CSV files only read.
env:NAME reads the location from that environment variable, so a password
stays off the command line. Details: docs/migrate.md",
        "export" => "\
keelson export --out <new folder> [--entities A,B] [--contract contract.yaml] [--db keelson.db | --database-url URL] [--json]

Writes every record (or those of the entities listed) to <out>/records.jsonl
in exactly the format `keelson import` reads, and their files to
<out>/files. Import it again with:
  keelson import <out>/records.jsonl --files-dir <out>/files
Ids, timestamps, versions, states, numbers and every kept version of a
document (byte for byte) are kept; computed values are left out. People,
keys, the audit log and contract history are not exported.
Details: docs/migrate.md",
        "test" => "\
keelson test [files or folders] [--contract contract.yaml] [--json]

Runs the contract tests: cases in tests/*.yaml beside the contract (or the
files and folders given). Each case starts from an empty database in memory,
loads its `given` records, makes its `when` actions through the app's real
rules as the person, role or connector it names, runs every automation they
set off to the end, then checks its `expect`. It never opens the app's
database or files, and nothing is sent. Prints PASS or FAIL per case, with
what was expected and what was found, and a summary; exits 1 if any case
fails. --json prints the results for a tool. Format: docs/contract-tests.md.",
        "automation" => "\
keelson automation try <name> <record id> [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] [--json]

A dry run: what the automation would do to that record, step by step (each step
run or skipped and why, each lookup and what it found, each record it would
create or change, the automations it would then set off), inside a transaction
that is always undone. Nothing is saved, no notification or push is made. When
contract.yaml differs from the live contract, it is tried as a proposed one
(the database's contract is not changed).

keelson automation run-existing <name> [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] [--batch 200]

Runs an automation that fires when a record is created (`when: { created: true }`)
once on the records made before it, a batch at a time. Each record gets an
ordinary run: as the automation's role, its `if` decides (a record it would not
accept is skipped), and every write is in the audit log as the automation. Safe
to stop and start again: a record already run (or queued) for this version of
the automation is not run twice, so running it again changes nothing. Change
the automation and a new pass covers every record again.

Prints each batch and the runs by status at the end; the runs (trigger
\"existing record\") are also in Build > Automations and
GET /api/v1/automations/runs?automation=<name>. A server using the same
database runs them too; the same pass is POST /api/v1/automations/<name>/existing
and the MCP tool run_automation_on_existing (owner).",
        "mcp" => "keelson mcp [--contract contract.yaml] [--db keelson.db] [--scope use|build]\n\nMCP over stdio for AI clients on this machine. Approval always stays with a human admin.",
        _ => return None,
    })
}

/// `keelson <command> --help` / `-h` anywhere after the command.
pub fn wants_help(rest: &[String]) -> bool {
    rest.iter().any(|a| a == "--help" || a == "-h")
}
