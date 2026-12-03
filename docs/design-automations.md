# Design: automations (internal, version 1)

Status: revised after review. Roadmap item 4. Parts 1 and 2 are built:
change, date and schedule triggers, the four actions, the queue, the runner
on every host and the runs API (see "Built so far" at the end); the Build
screen is not yet.

## Goal

Let a contract say "when this happens, do that" without a person clicking:
a deal won creates a follow-up task; a quotation past `valid_until` moves to
Expired; a job open more than 24 hours escalates; low stock raises a reorder
task. Version 1 is internal only: the actions change Keelson records.
Webhooks, email and calls to other systems come later as new action kinds on
the same queue.

Values derived from other records (leave taken, stock on hand, totals) stay
computed fields and rollups, not automations: they are always exact, while
an automation runs at least once.

## In the contract

```yaml
roles:
  ops_bot: { title: Automations }      # run_as must name a declared role

automations:
  won_followup:
    title: Follow up a won deal
    run_as: ops_bot
    when: { entity: Deal, moves: { to: Won } }
    if: "amount > 50000"
    do:
      - create:
          entity: Task
          data: { deal: "id", title: "'Kick-off for ' + name", due: "add_days(today(), 7)" }

  quote_expiry:
    run_as: ops_bot
    when: { entity: Quotation, date: valid_until, after: 1d }   # 00:00 the day after, app time
    if: "status == 'Issued'"
    do:
      - move: expire

  sla_escalate:
    run_as: ops_bot
    every: hourly                 # hourly | daily at HH:MM | weekly on <day> at HH:MM
    for: { entity: Job, where: "status == 'Open' and hours_between(opened_at, now()) > 24" }
    do:
      - move: escalate

  reorder:
    run_as: ops_bot
    when: { entity: StockMove, created: true }
    if: "product.on_hand < product.reorder_level"
    do:
      - create: { entity: Task, data: { product: "product", title: "'Reorder ' + product.name" } }
```

All values are expressions (the guard/invariant language, lookups allowed).

### Triggers

| Trigger | Fires |
|---|---|
| `created: true` | after a record is created |
| `changed: [fields]` | after an update changes a named stored field (no list: any stored field). Computed fields cannot be watched: trigger on the child instead |
| `moves: name` / `moves: { to: State }` | after that move / after reaching that state by any move |
| `date: field, before/after: Nd/Nh` | once per record per date value; a date with no time means 00:00 app time |
| `every:` + `for:` | on a schedule, once per matching record per slot |

`if:` is checked when the run starts, against the record as it is then.

### Actions (`do`, in order)

| Action | Effect |
|---|---|
| `update: {set}` | update this record |
| `update: {record: <ref>, set}` | update a linked record, only a `part_of` parent in v1 |
| `move: name` | a lifecycle move on this record (or `record:` its `part_of` parent) |
| `create: {entity, data}` | create a record |
| `for_each: {entity, via, where, do}` | `update`, `move` or `notify` on each record of `entity` whose ref `via` points at this one (at most 50). Each record's actions are one transaction with a row in `_automation_children`, so none is made twice; a refusal undoes that record's actions, is recorded and the others go on; the run then fails naming them and "Run again" retries only those (one no longer reached is `skipped`). Without transactions (the Worker) the row counts each action as it is made, so a retry continues the record from the next one |

## How it runs

- **Through the request path.** Each action is an internal request run
  through `route`/`handle` (defaults, blocked writes, the read check, scopes,
  field and entity access, guards, `roles:` on moves, invariants, `part_of`,
  numbering, document freezes, locks). A refused action fails the run; it is
  never forced.
- **Who acts.** `run_as` names a role declared in `roles:` (required; no
  implicit role, no admin). The actor is `automation:<name>` (cannot collide
  with an account: user names have no `:`). The audit row records that actor
  and the run id; the run records the person whose change fired it.
  `current_user` cannot be filled by an automation: validation refuses an
  automation whose move `set`s it or whose `create` target defaults to it, or
  that writes a `type: user` field.
- **The queue.** `_automation_runs`: automation, entity, record id, trigger,
  key, due_at, step (index of the last completed action), attempts, status
  (`queued`, `done`, `failed`, `cancelled`, `skipped`), error, error count,
  contract version, fired_by, chain depth, root event.
  - Keys: change triggers `(automation, entity, id, record version after the
    write)`; date `(automation, id, date value)`; schedule `(automation, slot,
    id)`. A unique key makes a retried request or a re-run harmless while a
    deal won twice fires twice.
  - The queue row is the **last statement** of the write, after the record
    and the audit row, inside the same `db.transaction`. Native (SQLite,
    Postgres): one transaction. Cloudflare Worker (Durable Object SQLite, no
    rollback): the write is synchronous, so the row is committed with the
    record, and a refusal earlier in the write never leaves a run behind.
- **Date triggers are future queue rows.** When a record is written, its
  date trigger's `due_at` is computed and its queued row replaced if the date
  changed (no scan of every record per tick). Adding a date automation only
  arms due times after the contract version that adds it was approved: no
  firing for history.
- **Steps.** Each action and the run's `step` are written together, so a
  retry continues after the last completed action, never repeats one.
- **Retries.** Only server and database errors retry (1 min, 10 min, 1 h).
  A rule refusal fails once; a repeat of the same failure increments the
  count on the one row instead of adding rows.
- **Contract changes.** At run time the automation is looked up in the live
  contract: removed or renamed → `cancelled`; record gone → `skipped`.
- **Loops and limits.** Writes made by a run can fire other automations up to
  chain depth 5, and at most 100 writes per root event; an automation never
  re-fires itself on the same record within one chain. The runner works in
  slices (about 200 ms or 100 runs) so it never holds up requests.
- **Runner.**
  - Native: a background thread every 30 s plus a kick after a write that
    queued something; it takes the same `write_lock` as requests. Postgres
    later: claim with leases (`FOR UPDATE SKIP LOCKED`).
  - Cloudflare Worker: a Durable Object alarm set to the earliest `due_at`
    (durable, retried by the platform), re-set after each slice.
  - `keelson dev`: runs queued work right after the request.
- **Schedules.** `last_slot` per automation; after downtime or a pause, catch
  up once, not once per missed slot. `for:` pages by id cursor, a few hundred
  records per slice, and only queues runs.
- **Batches (native only; refused on the Worker today).** Triggers fire from
  the final state at commit, once per (automation, record, move made).
- **Pause.** A switch outside the contract stops queuing; on resume, dates
  and schedules catch up once.
- **App timezone.** `app.timezone` is a fixed offset today; v1 keeps that
  (no daylight saving in Malaysia) and spec.md is corrected to match.

## Checks when a contract is proposed

Unknown entity/field/move/state; `if`/`where`/values that do not parse;
`run_as` not a declared role; `record:` not a `part_of` parent; unknown
`create.entity`; unsupported `every`; `current_user` cases above; a `create`
copying a field that some readers of the new record may not read (the same
`expr_reveals` / `lookup_leak` checks as computed fields); and change review
flags a new or wider `run_as` grant as widening access.

## Admin

Build → Automations: each automation, recent runs, failures with error and
count, "Run again", and pause. `GET /api/v1/automations/runs?status=failed`,
and the same over MCP.

## Not in version 1

Webhooks, email, notifications, calls to other APIs; `deleted` triggers;
writing to a linked record other than a `part_of` parent; copying a
quotation's lines into an invoice (roadmap item 3). Purchase approval's
"notify the approver" is a Task assigned to the approver until notifications
exist.

## Built so far

Change triggers (`created`, `changed`, `moves`), `if`, the four actions,
the contract checks, the queue, the runner (native thread, `keelson dev`,
stdio MCP, Worker alarm) and `GET /automations`, `GET /automations/runs`,
"Run again" and pause over REST and MCP. Decisions made while building it:

- `changed: true` watches any stored field (the "no list" case).
- A pause also holds runs already queued, not only new queuing; resuming
  wakes the runner.
- A move counts in a batch even on a record the same batch created.
- A run whose chain would pass depth 5 is recorded as `failed` with the
  reason, so it shows among failures and can be run again by an admin.
- Error text in the runs list is shown to admins only (it can quote a
  stored value); others see that there was an error.

Part 2, date triggers and schedules (`automations/clock.rs`):

- Offsets take days, hours or minutes (`30d`, `12h`, `15m`); with neither
  `before` nor `after` the run is due at the date itself.
- "Armed from" is per automation and its definition's fingerprint, kept in
  `_automation_settings` and set on any contract load that brings a new or
  changed date automation or schedule (not only on approval, so a contract
  edited on disk or rolled back is covered too).
- A date row already queued for the same date keeps its key when the
  offset changes; its due time is moved instead.
- While a date automation is paused its rows are still armed; they wait,
  and run once each on resume.
- A schedule's `where` is checked when the slot's pass reaches the record,
  `if` (optional) when the run starts.
- Date and schedule runs have `fired_by: clock` and start their own chain.
- Hourly slots are on the hour; there is no "hourly at :15" yet.
- After review: the arming fingerprint includes `app.timezone`; an
  automation that leaves the contract forgets its arming (a rollback or
  re-add arms again with a backfill); the date field is leak-checked like
  `if`; clock-fired runs start at most 100 a minute per automation, so a
  resumed backlog drains over minutes; the clock's tick counts inside the
  slice budget, and arming uses an index on (entity, record_id, automation).
