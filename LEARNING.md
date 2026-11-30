# Learning

What did not work, so it is not repeated. One line each:
`- <area>: <what failed> -> <do this instead> (<why>)`.
Keep it under 60 lines: merge, replace, or delete lines that code, tests or
docs now enforce. Hooks in `.claude/settings.json` prompt for entries.

- git: assumed branch was current -> `git fetch origin main` and compare before claiming a gap (concurrency had already merged)
- agents: parallel subagents hit the 5-hour usage limit -> resume them with SendMessage after reset, never respawn (work is kept)
- git: commits without `Signed-off-by` fail the `dco` check -> ask the owner; with their OK: `git -c user.name=.. -c user.email=.. rebase --signoff origin/main` + force-with-lease
- shell: `rm` in compound commands is blocked by the safety check -> write to a fresh file name instead of deleting
- approvals: `set` fields were editable after the move -> engine refuses changes to them outside their move
- documents: setting entity `access` aside for an outside audience let rollups/lookups/lines the viewer cannot read leak -> hide `outside_hidden` (read lists only) PLUS the viewer's own `access::hidden`, and filter lines by the viewer (documents.rs `hidden_for`)
- worker: re-running a request after fetching R2 bytes repeated committed writes -> core refuses with `fetch_needed` before writing and the worker re-runs only then (`files::take_fetch_refused`)
