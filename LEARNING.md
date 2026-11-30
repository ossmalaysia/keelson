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
- documents: audience check with a no-role actor hid every lookup and rollup through an entity with `access` rules -> set entity access aside, keep field `read` lists (documents.rs `outside_hidden`)
