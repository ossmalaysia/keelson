# Troubleshooting automations: a page and an alert (agreed 2026-12-04)

The owner of any Keelson app must be able to see that a rule failed, see why, fix the
rule and run it again, without reading the database. Everything below is generic core;
there is no AI in it. The REST and MCP calls already exist; this adds a screen and an alert.

## What exists
- `_automation_runs`: every run, its status (queued, done, failed, cancelled, skipped),
  the step it stopped at, the error, attempts.
- REST: `GET /api/v1/automations` (each rule, trigger, paused, run counts by status),
  `GET /api/v1/automations/runs?status=&automation=&limit=&offset=`,
  `POST /api/v1/automations/runs/{id}/retry`, `PUT /api/v1/automations/{name}/paused`,
  `POST /api/v1/automations/{name}/try` (dry run, Build > Tests).
- MCP: `list_automations`, the runs list, `retry_automation_run`, `pause_automation`, `try_automation`.

## New
1. **Build > Automations page** (owners and builders), built only on the calls above.
   - Card "Rules": a table, one row per rule: title, what fires it, done / skipped /
     failed counts, last run, Pause or Resume. Paused rules say so with a chip.
   - Card "Failed runs": a table: rule, record (a link to it), the step that broke,
     the error in plain words, when, attempts. Actions per row: "Try the rule"
     (opens Build > Tests with that rule and record chosen and runs the dry run) and
     "Run again" (retry). An empty state when nothing failed.
   - Both tables become cards on a phone. Errors from an action show inside its card.
2. **Alert**: when a run ends as failed (after its retries), each owner gets one
   notification, "<rule title> failed on <n> <entity>", linking to `#/Automations`,
   but only when this is the rule's first unresolved failure (no other run of the same
   rule is in `failed`). One alert per burst, not one per run, like connector alerts.
3. **The loop**: see the failure, try the rule on the record to see the step, change
   the rule in Build > Contract (checked under Tests), then Run again.

## Not in this
Automatic fixes; email or push beyond the existing notifications; editing a rule
from this page (the Contract page does that).

## The AI path (owner, 2026-12-04: "usually admin will ask AI to check and fix rules")
The admin usually asks their AI client to check and fix. The MCP tools already cover it;
what is added is the written procedure, in `skills/keelson/SKILL.md` ("A rule failed"):
1. `list_automation_runs` with `status: failed` (rule, record, step, error).
2. `try_automation` on that record: which step broke and what each lookup found.
3. Change the rule; `validate_change`; add or adjust a test case (`save_test`) and `run_tests`.
4. `propose_change` for the owner to approve (the AI never applies a contract itself).
5. After approval, `retry_automation_run` for each failed run, then list again to confirm.
The alert's text names the rule and says "ask your AI client to check it, or open Build > Automations".
