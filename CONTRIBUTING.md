# Contributing

## Build and test

```bash
cargo build -p keelson
```

```bash
cargo test --workspace && python3 scripts/smoke.py
```

`scripts/smoke.py` starts real servers on port 8931 and must pass before a
change is merged. Add a check there for any behaviour you add or fix.

## Ground rules

- The contract is the single source of truth. Rules live in the engine, never
  in the UI or a client.
- No change path may delete stored data.
- AI clients can propose; only an admin can approve. Do not add a way round it.
- Every surface (UI, REST, MCP) goes through `route()` so permissions and
  audit stay identical.
- Keep the built-in UI to grids and forms.

## Pull requests

Small and focused. Say what changed for a user, and how you tested it.
The licence is not yet decided (see README), so contribution terms are not
final either; raise an issue before sending substantial work.
