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
## Sign your work (DCO)

Keelson uses the [Developer Certificate of Origin](DCO) instead of a
contributor licence agreement. By signing off a commit you certify that you
wrote it, or otherwise have the right to submit it, under the project's
[Apache-2.0 licence](LICENSE).

Add the sign-off with `-s`:

```bash
git commit -s -m "Describe the change"
```

That appends `Signed-off-by: Your Name <you@example.com>` using your git
identity; use your real name. A pull request check fails if any commit lacks
it. To fix commits you already made:

```bash
git rebase --signoff main
```

## Governance

The project is led by Anchor Sprint Sdn Bhd, which decides what is merged and
released.
