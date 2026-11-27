# Keelson

> Working name (placeholder, trademark/domain not yet checked). Status: v0 spike.

**The contract is the app. AI proposes, owners approve, the engine enforces.**

Keelson gives AI a stable, governed, machine-checkable foundation for an app's
logic and data. See [`docs/intents.md`](docs/intents.md) and
[`docs/spec.md`](docs/spec.md).

## Layout

| Path | What |
|---|---|
| `crates/keelson-expr` | Expression language (spec §5): parser, evaluator, trace |
| `crates/keelson-contract` | Contract model (spec §4): load + validate |
| `crates/keelson-engine` | Rule engine: computed fields, invariants, lifecycle transitions, explain trace |
| `crates/keelson` | CLI + server: `init`, `validate`, `serve` (SQLite, REST, built-in UI) |
| `templates/crm`, `templates/empty` | CRM template contract; empty workspace |
| `ui/index.html` | Built-in Use-mode UI (grid + form) |

## Quick start

```bash
cargo build -p keelson
./target/debug/keelson init --template crm myapp
./target/debug/keelson validate myapp/contract.yaml
./target/debug/keelson serve --contract myapp/contract.yaml --db myapp/keelson.db --port 8080
```

Then open `http://localhost:8080/`.

To pick a template in the browser instead, run `keelson serve` where no contract
exists yet: the UI opens a template gallery (or start from an empty workspace).
`keelson templates` lists what is available; any `templates/<id>/contract.yaml`
on disk is added to the gallery.

## Status of this spike

This is a time-boxed first slice, not the v1 scope in the spec. Working: contract-driven
SQLite records API with field validation, lifecycle/guard/invariant enforcement,
computed fields, audit log, `GET /api/v1/explain/{Entity}/{id}` and the grid/form UI.
The contract shape is a simplified single file, not yet the spec §4 format. Not yet built:
change management and hot reload (§11), policies and access (§8), MCP (§9.2),
webhooks (§9.3), commands and the full execution pipeline (§6), decision tables, automations, views,
Postgres adapter (§7), Build mode (§12).

## Licence

Proposed: Apache-2.0 (not yet confirmed — see intents §9).
