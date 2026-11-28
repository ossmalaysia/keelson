# Keelson

> Working name (placeholder, trademark/domain not yet checked). Status: early build, not the full v1 scope.

**The contract is the app. AI proposes, owners approve, the engine enforces.**

Keelson gives AI a stable, governed, machine-checkable foundation for an app's
logic and data. One contract file defines entities, fields, computed values,
invariants and lifecycles; one small binary serves a grid/form UI, a REST API
and an MCP endpoint on top of SQLite. See [`docs/intents.md`](docs/intents.md)
and [`docs/spec.md`](docs/spec.md).

## Get it running

1. Download the binary for your platform from the repository's GitHub
   Releases (pushing a `v*` tag builds Linux, Windows and macOS binaries and
   attaches them). Or build it: `cargo build --release -p keelson`.
2. In an empty folder:

```bash
keelson serve
```

3. Open `http://localhost:8080/`. **The first person to open a new server
   creates the admin account** (user name and password). Then pick the **CRM**
   template or an **Empty workspace**. This writes `contract.yaml` and `keelson.db` in that folder.

`keelson serve` options: `--contract contract.yaml --db keelson.db --host 127.0.0.1 --port 8080`.

## Use it

- **Records:** grid and form per entity. Every write goes through the engine:
  required fields, enums, lifecycle transitions and guards, invariants.
- **Explain:** open a record and press Explain to see each computed value and
  rule with its evaluation trace.
- **Audit:** every write, proposal and approval, with who and which surface.

## Change the app (Build)

Nothing changes the live app without an owner's approval.

1. Propose a new contract: from the **Contract** page, or from an AI client
   through MCP (`get_contract` → `validate_change` → `propose_change`).
2. Keelson validates it and reports the plain-language diff and the impact on
   existing data.
3. An owner presses **Approve and apply** on the **Changes** page. It is live
   on the next request, no restart. Every contract version is kept and can be
   rolled back.

Removing a field or entity hides it; stored values are kept and come back if
it is restored.

## Connect an AI client (MCP)

```bash
claude mcp add --transport http keelson http://localhost:8080/mcp
```

MCP clients that support OAuth (claude.ai custom connectors, Claude Code)
connect by **signing in**: add the URL `https://<your-host>/mcp`, and Keelson
shows its sign-in page. The person signs in with their Keelson account and
chooses what the client may do. The client gets short-lived tokens tied to
that person (dynamic client registration + PKCE), so every action is audited
under their name.

Local stdio alternative: `keelson mcp --contract contract.yaml --db keelson.db`.
The **Connect** page in the UI shows the exact commands for your workspace.

## Build a full app with Claude Code

Claude Code can build a front-end (for example Next.js) and its Keelson
backend together, test them locally, and then propose the backend change to
your real server for approval.

1. In the project folder, install the skill so Claude knows the flow:

```bash
keelson claude-skill
```

2. Ask Claude Code for the app. It then:
   - runs `keelson dev` (a local backend that reloads `contract.yaml` on every
     edit and needs no sign-in from that machine),
   - edits the contract and builds the front-end against the REST API
     (`/api/v1/openapi.json` describes it),
   - tests the two together,
   - runs `keelson diff` and `keelson propose` against your real server.
3. You approve the proposal on the server's **Changes** page.

[`examples/nextjs`](examples/nextjs) is a working example;
[`skills/keelson/SKILL.md`](skills/keelson/SKILL.md) is the skill.
Front-ends call Keelson from their server side with an API key. One key means
Keelson sees the front-end, not the individual person, in its audit log.

## People, roles and sharing it with your company

- **First login is the admin.** On a new server the first account created is
  the admin. From the machine running Keelson this needs nothing extra. From
  any other machine (for example through a tunnel) it also needs the setup
  code printed in the server console, so a stranger cannot claim a public
  address first.
- **Admin adds everyone else** in **Settings → People**, with a role:

| Role | Can |
|---|---|
| Staff (`use`) | Read and write records, explain, audit |
| Builder (`build`) | Also read the contract and propose changes |
| Admin (`owner`) | Also approve, reject and roll back changes; manage people and API keys |

- **AI clients act as the person who connected them**, capped at Builder: an
  AI client can propose a change but never approve one.
- **API keys** (Settings → API keys) are for scripts and integrations that
  cannot sign in; send `Authorization: Bearer <key>`.
- **Locked out?** On the server machine:

```bash
keelson user reset-password --name <admin>
```

To publish it through a Cloudflare Tunnel and connect Claude, follow
[`docs/deploy-cloudflare.md`](docs/deploy-cloudflare.md).

## Layout

| Path | What |
|---|---|
| `crates/keelson` | CLI + server: REST, MCP, keys, change management, embedded UI |
| `crates/keelson-engine` | Rule engine: computed fields, invariants, lifecycle transitions, explain trace |
| `crates/keelson-expr` | Expression language (spec §5): parser, evaluator, trace |
| `crates/keelson-contract` | Typed contract model (not yet used by the server) |
| `templates/` | `crm`, `empty`; any `templates/<id>/contract.yaml` beside the binary joins the gallery |
| `ui/` | Built-in UI (single HTML file) and image assets |
| `skills/keelson` | Claude skill: build flow, contract format, API |
| `examples/nextjs` | Example Next.js front-end on a Keelson backend |
| `scripts/smoke.py` | End-to-end test of REST, MCP, keys and changes |

## Not built yet

Record-level and field-level policies (§8): everyone who can sign in sees all
records; roles only separate using, building and approving. Also: SSO, email
password reset, two-factor sign-in, the spec §4 contract format (this uses a
simplified single file), commands, decision tables, automations, views,
webhooks, Postgres, AI chat inside Build mode, encryption at rest. The server
is single-threaded and suited to a small team.

## Licence

Proposed: Apache-2.0 (not yet confirmed — see intents §9).
