# Design: automations (internal, version 1)

Status: proposal, for review. Roadmap item 4.

## Goal

Let a contract say "when this happens, do that" without a person clicking:
a deal won creates a follow-up task; a quotation past `valid_until` moves to
Expired; a job open more than 24 hours escalates; approved leave deducts from
the balance. Version 1 is internal only: the actions change Keelson records.
Webhooks, email and calls to other systems come later.

## In the contract

```yaml
automations:
  won_followup:
    title: Follow up a won deal
    when: { entity: Deal, moves_to: Won }
    if: "amount > 50000"
    do:
      - create:
          entity: Task
          data: { deal: "{id}", title: "Kick-off for {name}", due: "{today + 7}" }

  quote_expiry:
    when: { entity: Quotation, date: valid_until, after: 0d }
    if: "status == 'Issued'"
    do:
      - move: expire

  sla_escalate:
    every: hourly                 # hourly | daily at HH:MM | weekly on <day> at HH:MM (app timezone)
    for: { entity: Job, where: "status == 'Open' and hours_since(opened_at) > 24" }
    do:
      - move: escalate

  leave_balance:
    when: { entity: Leave, moves: approve }
    do:
      - update:
          record: employee        # a ref field on the record: acts on the linked record
          set: { leave_taken: "employee.leave_taken + days" }
```

### Triggers (`when`, or `every` + `for`)

| Trigger | Fires |
|---|---|
| `created` | after a record is created |
| `changed: [fields]` | after an update changes any of the named fields (no list: any field) |
| `moves_to: State` | after the record reaches that state by any move |
| `moves: name` | after that named move |
| `deleted` | after a delete (actions see the record as it was) |
| `date: field, before/after: Nd/Nh` | once per record when `field ± offset` is reached; re-armed if the field changes |
| `every:` + `for:` | on a schedule, once per record matching `where` |

`if:` is an expression on the record (same language as guards and
invariants, lookups allowed), checked when the run starts, not when queued.

### Actions (`do`, run in order)

| Action | Effect |
|---|---|
| `update: {set}` | update this record |
| `update: {record: ref_field, set}` | update the linked record |
| `move: name` | make a lifecycle move on this record (or `record:` a linked one) |
| `create: {entity, data}` | create a record; `{field}` / expressions read the trigger record |

Values are expressions or `{…}` templates over the trigger record (the same
templating as document numbers), plus `today`, `now`.

## How it runs

- **Same rules as a person.** Every action goes through the normal write path:
  field access, entity access, lifecycle guards, `roles:` on moves, invariants,
  `part_of` checks, numbering, document freezes, locks. A refused action is a
  failed run, never a forced write.
- **Who acts.** Each automation runs as `run_as: <role>` (default: a built-in
  `automation` role that has no access until the contract grants it).
  It never runs as admin. `user` in guards and `set: current_user` resolve to
  a system actor named after the automation; the audit log records
  `surface = automation:<name>`.
- **Queue, not inline.** A trigger writes a row to `_automation_runs`
  (automation, entity, record id, trigger, due_at, attempts, status, error) in
  the same transaction as the change that fired it. A runner picks due rows
  and runs each in its own transaction. So the user's save never waits on or
  fails because of an automation, a crash cannot lose a run, and a run is
  never half-applied.
- **No transactions on the Cloudflare Worker (D1).** There the queue row is
  written right after the change; runs are idempotent by (automation, record,
  trigger key) so a retried request cannot queue twice.
- **Runner.**
  - Native server: a timer every 30 s, plus an immediate kick after a write
    that queued something.
  - Cloudflare Worker: a Cron Trigger every minute; plus `ctx.waitUntil` after
    a write that queued something.
  - `keelson dev`: runs queued work immediately after the request, so a
    developer sees the effect at once.
- **Date and schedule triggers.** The runner scans for records whose date
  trigger is due and has not fired (`_automation_fired`: automation, record,
  key = the date value it fired for). A change to the date field gives a new
  key, so it fires again. Schedules keep `last_run` per automation and catch
  up once (not once per missed slot) after downtime.
- **Retries.** A failed run retries 3 times (1 min, 10 min, 1 h), then stays
  `failed` with its error. A run refused by a rule (409/403/422) does not retry:
  the rule will refuse again.
- **Loops.** A write made by an automation can trigger other automations, up
  to a chain depth of 5 (carried on the queue row). Beyond it the run fails
  with `automation_loop`. An automation never re-triggers itself on the same
  record within one chain.
- **Batches.** Triggers inside `POST /api/v1/batch` queue at commit, one per
  record and automation, from the final state.

## Admin

- Build → Automations: each automation, its last runs, failures with the
  error, "Run again" for a failed run, and a pause switch (stored outside the
  contract, so pausing needs no contract change).
- `GET /api/v1/automations/runs?status=failed`, and the same over MCP.
- Contract validation: unknown entity/field/move/state, `if`/`where`
  expressions that do not parse, `run_as` roles that do not exist,
  `update.record` that is not a ref, `create.entity` unknown, unsupported
  `every` text.

## Not in version 1

Webhooks, email, calls to other APIs, an events feed. Adding them later means
new action kinds on the same queue; the trigger side does not change.

## Open questions for review

1. Is per-automation `run_as` role the right access model, or should actions
   run with the access of the person whose change fired them?
2. `changed: [fields]` — compare against the stored record before the write;
   is "changed" for computed fields needed?
3. `for:` over many records on a schedule (10k jobs): page through in chunks,
   one transaction each?
4. Is the D1 path (no transaction) acceptable as "at least once" with
   idempotent queue keys?
