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

3. Open `http://localhost:8080/`. Pick the **CRM** template or an **Empty
   workspace**. This writes `contract.yaml` and `keelson.db` in that folder.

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
shows a sign-in page where the person enters their own key once and chooses
what the client may do. The client gets short-lived tokens, never the key
(dynamic client registration + PKCE). A static `Authorization: Bearer <key>`
header also works.

Local stdio alternative: `keelson mcp --contract contract.yaml --db keelson.db`.
The **Connect** page in the UI shows the exact commands for your workspace.

## Keys, and sharing it with your company

With no API keys the server is in **open mode**: it treats the local user as
owner and answers only on `localhost` (a tunnel hostname gets `403` until a
key exists). Create keys before sharing it:

```bash
keelson key create --name jazz --scope owner
```

```bash
keelson key create --name sales-claude --scope use
```

| Scope | Can |
|---|---|
| `use` | Read and write records, explain, audit |
| `build` | Also read the contract and propose changes |
| `owner` | Also approve, reject and roll back changes |

Give AI clients `use` or `build`, never `owner`. To publish it through a
Cloudflare Tunnel and connect Claude, follow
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
| `scripts/smoke.py` | End-to-end test of REST, MCP, keys and changes |

## Not built yet

Per-user roles and record/field-level policies (§8): every key holder sees all
data within its scope. Also: user accounts and SSO (OAuth sign-in uses the
person's Keelson key), the spec §4 contract format (this uses a
simplified single file), commands, decision tables, automations, views,
webhooks, Postgres, AI chat inside Build mode, encryption at rest. The server
is single-threaded and suited to a small team.

## Licence

Proposed: Apache-2.0 (not yet confirmed — see intents §9).
