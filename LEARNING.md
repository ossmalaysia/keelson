# Learning

What did not work, so it is not repeated. One line each:
`- <area>: <what failed> -> <do this instead> (<why>)`.
Keep it under 60 lines: merge, replace, or delete lines that code, tests or
docs now enforce. Hooks in `.claude/settings.json` prompt for entries.

- git: assumed branch was current -> `git fetch origin main` and compare before claiming a gap (concurrency had already merged)
- agents: parallel subagents hit the 5-hour usage limit -> resume them with SendMessage after reset, never respawn (work is kept)
