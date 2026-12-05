<p align="center"><img src="ui/assets/icon.png" width="72" alt=""></p>

# Keelson

**The contract is the app. AI proposes, owners approve, the engine enforces.**

Keelson is a small backend for business apps that AI can extend safely. One
file, the *contract*, defines your data, rules and workflow. One program
serves a ready-to-use screen, a REST API and an AI connection (MCP) on top of
it. AI can propose changes to the app; nothing goes live until an admin
approves it, and no stored data is deleted by a change.

> Status: early build (v0.0.x), suitable for trials and small teams. "Keelson"
> is a working name. See [what is not built yet](#not-built-yet).

| | |
|---|---|
| ![Records grid](docs/images/03-records-grid.png) | ![A change waiting for approval](docs/images/05-change-approval.png) |
| Work with records in a grid and form | AI or a developer proposes; an admin approves |

## Who it is for

- **Business owners** who want a working CRM or operations app quickly, want
  to ask AI for new fields and rules, and want to approve each change in plain
  language without risking their data.
- **Developers and agencies** who want a backend they do not rebuild per
  project: contract in git, a stable REST/MCP surface, and a safe path for
  AI-assisted changes from local testing to production.

## Build your app with an AI coding tool

Install Keelson (below), then in an empty project folder:

```bash
keelson skills install
```

Open that folder in your AI coding tool (Codex, Gemini CLI, Claude Code,
Cursor, Copilot or another that reads `AGENTS.md`) and describe the app you
want ("track customers, jobs and technicians; technicians see only their own
jobs"). The AI writes the contract, tests the rules and roles, builds your
front-end on Keelson's API, and starts it.

## Start in five minutes (no coding)

1. **Install it.** On Windows, in PowerShell:

   ```powershell
   irm https://raw.githubusercontent.com/ossmalaysia/keelson/main/install.ps1 | iex
   ```

   On macOS or Linux:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/ossmalaysia/keelson/main/install.sh | sh
   ```

   Or download the program for your computer from the **Releases** page.
   If you have Node.js, `npm install -g @ossmalaysia/keelson` works too.

2. **Run it** in an empty folder:

   ```bash
   keelson serve
   ```

   If another terminal says `keelson` is not recognized, close it and open a
   new one: it was open before the install.

3. **Open** `http://localhost:8080`. The first person in creates the admin
   account.

   ![Create the admin account](docs/images/01-create-admin.png)

4. **Pick a starting point**: the CRM template, or an empty workspace.

   ![Template gallery](docs/images/02-template-gallery.png)

5. **Use it.** Add companies and deals. The rules are enforced for everyone,
   on every screen and for every AI client. Press **Explain** on a record to
   see how a value was calculated.

   ![A rule refusing a change, with the explanation](docs/images/04-rule-and-explain.png)

6. **Add your team** in **Settings → People**.

   ![People and roles](docs/images/06-settings-people.png)

To keep it running after you close the terminal, [run it as a service](#run-it-as-a-service).
To let staff reach it from outside the office, see
[sharing it with your company](#sharing-it-with-your-company).

## Roles

| Role | Can |
|---|---|
| Staff | Read and write records, explain, see the audit log |
| Builder | Also read the contract and propose changes |
| Admin | Also approve, reject and roll back changes; manage people and API keys |

The first account on a new server is the admin. An AI client acts as the
person who connected it and is capped at Builder: it can propose a change but
never approve one.

Those three decide what a person may do to the app. **Who sees which records
and fields** is set in the contract, with roles of your own:

```yaml
roles:
  sales:   { title: Sales }
  manager: { title: Sales manager, inherits: [sales] }
entities:
  Deal:
    fields:
      owner: { type: user, default: current_user }
      cost: { type: money, read: [manager], write: [manager] }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
```

Sales people then see only their own deals and never the cost; managers see
everything. The same rules apply on the screen, through the API and to any AI
client. Settings shows a plain "who can do what" summary.

A lifecycle move can need a role, check who is making it, and record who did:

```yaml
- name: approve
  from: [Submitted]
  to: Approved
  roles: [manager]
  guard: "requested_by != user.name"
  message: "You cannot approve your own request"
  set: { approved_by: current_user, approved_on: today }
```

Only managers may approve, never their own request, and Keelson fills in who
approved it and when.

## Changing the app

1. **Propose** a new contract: from the **Contract** page, from an AI client,
   or from a developer's machine with `keelson propose`.
2. **Review**: Keelson shows what changes in plain language and what it means
   for existing data.
3. **Approve**: an admin presses *Approve and apply*. It is live on the next
   request, with no restart. Every version is kept and can be rolled back.

Removing a field or entity hides it; stored values are kept and return if it
is restored.

## Connect an AI client (Claude, ChatGPT, Gemini, Cursor or any MCP client)

![Sign-in page shown when an AI client connects](docs/images/08-ai-sign-in.png)

Add `https://<your-address>/mcp` as a custom connector in Claude (or
`claude mcp add --transport http keelson <url>` in Claude Code). Keelson shows
its sign-in page; the person signs in with their own account and chooses what
the client may do. Every action is recorded under that person's name. The
**Connect** page inside Keelson shows the exact steps for your server.

Any MCP client also gets Keelson's guides: the resource `keelson://app/guide`
(this app's records, moves, what needs approval and how errors work, as the
person may see them) and, for a build connection, `keelson://skills/keelson`
and `keelson://skills/port`, with the prompts `work-with-this-app`,
`build-an-app` and `port-an-app`.

## For developers

### Build an app with an AI coding tool

An AI coding tool can build a front-end (for example Next.js) and its Keelson
backend together, test them locally, then propose the backend change to your
real server.

```bash
npx @ossmalaysia/keelson skills install
```

That puts [the Keelson guide](skills/keelson/SKILL.md) and [the port
guide](skills/keelson-port/SKILL.md) where each tool reads them: a marked
section of `AGENTS.md` and `GEMINI.md` (the rest of those files is left
alone), Claude Code skills and Cursor rules. `--for agents|gemini|claude|cursor`
narrows it; `keelson skills print` writes a guide to stdout for anything else.
Then ask your AI tool for the app. It will:

1. run `keelson dev`, a local backend that reloads `contract.yaml` on every
   edit and needs no sign-in on that machine;
2. edit the contract and build the front-end against the REST API
   (`/api/v1/openapi.json` describes it);
3. test the two together;
4. run `keelson diff` and `keelson propose` against your real server, where
   an admin approves.

![Example Next.js front-end on Keelson](docs/images/09-nextjs-example.png)

[`examples/nextjs`](examples/nextjs) is a working example. Front-ends call
Keelson from their server side with an API key (Settings → API keys); browsers
on other origins are refused. With one key, the audit log shows the front-end
rather than the individual person.

### The contract

```yaml
keelson: 1
app: { name: crm, title: CRM }
entities:
  Deal:
    fields:
      title: { type: text, required: true }
      stage: { type: enum, values: [Lead, Qualified, Proposal, Won, Lost], default: Lead }
      amount: { type: money, required: true }
      probability: { type: number, default: 10 }
      lost_reason: { type: text }
    computed:
      weighted_amount: { type: money, expr: "amount * probability / 100" }
    invariants:
      - { id: amount_non_negative, expr: "amount >= 0", message: "Deal amount cannot be negative" }
    lifecycle:
      field: stage
      initial: Lead
      states: [Lead, Qualified, Proposal, Won, Lost]
      transitions:
        - { name: qualify, from: [Lead], to: Qualified }
        - { name: lose, from: [Lead, Qualified, Proposal], to: Lost, guard: "lost_reason != ''" }
```

The full reference is in [the skill](skills/keelson/SKILL.md); the complete
CRM is [`templates/crm/contract.yaml`](templates/crm/contract.yaml).

### Attachments

A `file` field holds a file, or several with `multiple: true`.

```yaml
quote: { type: file, label: Quote, accept: [pdf, image/*], max_mb: 10, multiple: false }
```

Upload first, then set the field to the returned id:

- `POST /api/v1/files` with the raw file as the body and the headers
  `X-Filename` (percent-encoded) and `Content-Type`. It returns
  `{ id, name, mime, size, sha256 }`. Until a record uses it, the file is
  visible only to the person who uploaded it.
- `GET /api/v1/files/{id}` downloads it. It follows the record's access rules:
  if the caller cannot read the record or the field, the answer is 404.

A record read gives `{ id, name, mime, size }` for the field. Send the id on
create or update; send `null` to remove the file. Where the files are
kept is a server setting, not part of the contract: the program and container
use a `files/` folder next to the database; the Cloudflare Worker uses an R2
bucket bound as `FILES` ([how](docs/deploy-cloudflare-worker.md#attachments)),
and answers 501 without one. Uploads are limited to 10 MB unless you set
`KEELSON_MAX_UPLOAD_MB`.

### Documents and assets

An entity can declare documents, such as a quotation or an invoice, as a
short `layout` of blocks in the contract (header, boxes, a table of lines
with totals, terms, images, text), which Keelson draws as HTML and as a PDF
of its own making, with no browser; a free HTML `template` is the advanced
option. Each says who it is for: a `customer` or
`supplier` document never shows a field with a `read` list (such as cost),
whoever prints it. On a move such as `issue` the document is kept exactly as
it was, and a re-issue keeps a new version.

```yaml
assets:
  logo: { kind: image, title: Company logo, required: true }
entities:
  Quotation:
    documents:
      quotation:
        title: Quotation
        audience: customer
        freeze_on: issue
        lines: { entity: QuotationLine, via: quotation, sort: position }
        layout:
          - header: { logo: logo, title: QUOTATION, text: ["**{company_name}**"] }
          - table:
              rows: lines
              columns: [{ title: DESCRIPTION, text: ["**{title}**"] }, { title: AMOUNT, value: amount, money: true }]
              total: { label: TOTAL, sums: { amount: subtotal } }
```

`GET /api/v1/documents/{Entity}/{id}/{doc}` gives the HTML (a draft until it
is issued), `?format=pdf` the PDF, `?format=json` the data it shows. Logos, stamps and signatures are uploaded once by an admin on
**Build → Assets** (`PUT /api/v1/assets/{name}`), kept as versions that can be
restored. See the [skill](skills/keelson/SKILL.md#documents) for the blocks,
the template language and a full quotation.

### Commands

| Command | Purpose |
|---|---|
| `keelson serve` | Run the server (`--contract`, `--db` or `--database-url`, `--host`, `--port`, `--public-url`) |
| `keelson update` | Replace the program with the latest release (`--check` to only look, `--version v0.0.5` for a chosen one). Data and the contract are unchanged. |
| `keelson service install` | Install as an OS service that starts at boot |
| `keelson dev` | Local build-and-test backend with live reload |
| `keelson validate [file]` | Check a contract |
| `keelson pull` | Fetch another server's live contract to start a change from |
| `keelson diff` / `keelson propose` | Compare a contract with another server; submit it for approval |
| `keelson mcp` | MCP over stdio for a local AI client |
| `keelson backup --out <folder>` | Consistent copy of the database and contract while running |
| `keelson user …` / `keelson key …` | Manage accounts and API keys from the server machine |
| `keelson skills install` / `print` | Put the Keelson guides where AI coding tools read them (`claude-skill` still works) |
| `keelson templates` / `keelson init` | List templates; write one to a folder |

Every command also runs without installing, as `npx @ossmalaysia/keelson <command>`.

### Build from source

```bash
cargo build --release -p keelson
```

```bash
cargo test --workspace && python3 scripts/smoke.py target/release/keelson
```

`scripts/smoke.py` starts real servers and drives REST, MCP, OAuth, accounts,
change approval and the dev/propose flow end to end.

| Path | What |
|---|---|
| `crates/keelson-core` | Everything not tied to a platform: request handling, sign-in, access rules, records, changes, REST, MCP, OpenAPI, the database interface. Compiles to WebAssembly |
| `crates/keelson` | The native program: command line, socket loop, service mode, dev mode, SQLite and PostgreSQL drivers |
| `crates/keelson-worker` | The Cloudflare Worker: the core on Durable Object SQLite |
| `crates/keelson-engine` | Rule engine: computed fields, invariants, lifecycles, explain trace |
| `crates/keelson-expr` | Expression language: parser, evaluator, trace |
| `templates/`, `ui/` | Built-in templates; the single-file UI and its images |
| `skills/`, `examples/nextjs` | Guides for AI tools (build, port); example front-end |
| `npm/`, `install.sh`, `install.ps1` | npm launcher and install scripts |
| `Dockerfile`, `docker-compose.yml` | Container image; Keelson with an optional Cloudflare Tunnel |
| `docs/` | [Technical design](docs/architecture.md), [cloud deployment](docs/deploy-cloud.md), [operations](docs/operations.md), [performance baseline](docs/performance.md), [Cloudflare and Claude setup](docs/deploy-cloudflare.md), [product intents](docs/intents.md), [specification](docs/spec.md) |

## Run it as a service

So Keelson starts with the computer and keeps running. Needs administrator
rights (`sudo` on macOS and Linux, an elevated terminal on Windows).

```bash
keelson service install --dir /path/to/data-folder --port 8080
```

`keelson service status`, `stop`, `start` and `uninstall` manage it. Details,
backups and recovery are in [docs/operations.md](docs/operations.md).

An entity can also be filled from an outside source (first: a Microsoft 365 mailbox); see
[docs/connectors.md](docs/connectors.md).

## Sharing it with your company

Keelson listens only on the local machine by default.

- **In the cloud:** choose the database (the built-in SQLite file, or
  PostgreSQL such as Supabase or Render) and where the program runs. See
  [docs/deploy-cloud.md](docs/deploy-cloud.md).

  ```bash
  docker run -d -p 127.0.0.1:8080:8080 -v keelson-data:/data ghcr.io/ossmalaysia/keelson
  ```

- **On Cloudflare, with no server of your own:** the same logic compiled to
  WebAssembly, with the data in Cloudflare's built-in SQLite. Each release
  includes the built Worker, so deploying needs only Node.js. See
  [docs/deploy-cloudflare-worker.md](docs/deploy-cloudflare-worker.md).

- **From a machine in your office:** publish it through a Cloudflare Tunnel on
  your own domain. See [docs/deploy-cloudflare.md](docs/deploy-cloudflare.md).

Either way, create the admin account before you publish it.

## Not built yet

What we may build next is in the [roadmap](docs/roadmap.md).

- Access rules based on teams or reporting lines ("my team's deals"). Rules
  can use the person's own name and roles, and values read through links
  ("jobs of the accounts I own").
- Single sign-on, email password reset, two-factor sign-in.
- Clean-up of files no longer attached to a record (they are kept).
- A parent's rules are re-checked when one of its lines changes only when the
  line's link says `part_of: true`; saving several records in one step
  (`POST /api/v1/batch`) is not available on the Cloudflare Worker.
- Emailing documents, and making many at once. A free HTML template has no
  PDF from the server (the browser saves it as PDF); layouts do. PDFs do not
  shape scripts that join letters (Tamil, Arabic).
- The full contract format in the specification (this build uses a simplified
  single file), commands, decision tables, automations, views, webhooks.
- Moving an existing SQLite workspace into PostgreSQL.
- AI chat inside Keelson. AI works through a connected client such as Claude.

## Security

See [SECURITY.md](SECURITY.md) for how to report a vulnerability.

## Licence

[Apache-2.0](LICENSE). Copyright 2026 Anchor Sprint Sdn Bhd.

Contributions are welcome under the [Developer Certificate of Origin](DCO); see [CONTRIBUTING.md](CONTRIBUTING.md).
