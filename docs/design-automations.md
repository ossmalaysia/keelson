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

A step may have its own `if:` (beside the action, not inside a `for_each`),
worked out on the record as the earlier steps left it: not true, the step is
passed over and the run goes on. So later steps can depend on what earlier
ones did, e.g. `if: "customer == null"` after a step that may have set it.

### Actions (`do`, in order)

| Action | Effect |
|---|---|
| `update: {set}` | update this record |
| `update: {record: <ref>, set}` | update a linked record, only a `part_of` parent in v1 |
| `move: name` | a lifecycle move on this record (or `record:` its `part_of` parent) |
| `create: {entity, data}` | create a record |
| `for_each: {entity, via, where, do}` | `update`, `move` or `notify` on each record of `entity` whose ref `via` points at this one (at most 50). Each record's actions are one transaction with a row in `_automation_children`, so none is made twice; a refusal undoes that record's actions, is recorded and the others go on; the run then fails naming them and "Run again" retries only those (one no longer reached is `skipped`). Without transactions (the Worker) the row counts each action as it is made, so a retry continues the record from the next one |

### Finding records by a value

In an automation's `if`, a step's `if` and the values of `update` and
`create` (not a schedule's `for.where`, not inside a `for_each`, and not in an
automation that sends notifications), three functions read other records:

| Expression | Gives |
|---|---|
| `find(Contact, email, sender)` | the id of the one Contact whose `email` equals `sender`; null when none or several do |
| `find(Contact, email, sender).customer` | the one `customer` of the Contacts that match (those with none set say nothing); null when none match or they differ |
| `count(Contact, email, sender)` | how many Contacts match |

For "there is none", write `count(...) == 0`: `find(...) == null` also holds
when several match (two contacts with one address, a domain listed twice).

- Use numbers for `number` and `money` fields, and text for other fields.
  A list matches any of its values. Text is ignored on number and money fields.
  `find(Contact, email, addresses(to)).customer` gives the customer of the known
  contacts among the recipients, null when they belong to two customers.
- An `email` field is compared ignoring case and surrounding spaces (with its
  own index on the lower-cased, trimmed text). Other text matches exactly.
- As the automation's role: a record its `where` hides, or a field it may not
  read (to match on or to give back), is not found.
- Bounded: the field must be indexed (`index: true`, `unique`, `searchable`, a
  `ref`, or an indexed computed field), or the contract is refused; one
  lookup reads at most 200 records and matches at most 50 values (past
  either, null: no answer rather than part of one); one run makes at most 20
  lookups (past that, the run fails saying so).
- A derived value to find by is an indexed computed field:
  `email_domain: { type: text, expr: "domain(email)", index: true }`. Every
  computed value is kept with the record when it is written; `index: true`
  (only for `type: text`/`email` worked out from the record's own stored
  fields, no clock, link or rollup) makes the kept value exact and indexed.
  Records written before the field existed or its expression changed are
  worked out again when the contract loads, once per expression.
- Text helpers (everywhere): `domain(address)` (lower-cased, `''` for a
  non-address) and `addresses(text)` (the addresses in a comma- or
  semicolon-separated list, lower-cased, each once).
- Checks: the entity, field and `.field` exist; the field is indexed; a
  value found and stored (or deciding an `if`) is readable, entity and
  field, by every role that can read the field it lands in. A `where` that
  limits which of those records a reader sees is not required: which record
  is found is decided by a value the written record already holds.

### Named values (`let`)

```yaml
let:
  labels: "['Name', 'Email', 'Company']"
  email: "labelled(body, 'Email', labels)"
  address: "lower(trim(email))"
if: "is_email(email)"
```

`let` names values worked out once per run, on the record as it is when the
run starts, before `if` and `do`, in the order written (a later name may use
an earlier one). The automation's `if`, each step's `if` and every step's
values read them by name. A name is lower-case letters, digits and `_`, and
may not hide a field of the entity that fired, an `as:` name or a word of the
language (`id`, `user`, `null`, a function). A `find` or `count` in a `let`
counts once toward the run's 20 lookups however often the name is read. For
the leak checks a name counts as the fields its expression reads (so
`shares` still decides). Not in an automation that sends notifications. The
change review lists the names when they are added or changed. The values are kept with the run: "Run again" after a later step failed uses the same values, not ones worked out again.

### Naming a record a step makes

`create: { entity: Customer, as: lead, data: {...} }` lets later steps read
`lead.id` and `lead.<field>` (as the role may read it): create a Customer,
then a Contact with `customer: "lead.id"`, then set fields on the record that
fired. A create passed over by its `if` (or still to come) leaves `lead` a
record with no values, so `lead.id` is null (`coalesce(lead.id, ...)`). The
name and id are written with the step (`_automation_runs.named`), so a run
that stops after it and is run again still knows the record. Values read
from it are not leak-checked again: they were worked out by this
automation's own expressions, checked where the record was made.

### Text from a form, and codes

- `labelled(body, 'Company', ['Name', 'Email', 'Company', 'Phone'])`: for
  plain-text form mails (each label on its own line, its value on the next,
  an empty value has no line): the next non-empty line after the first line
  that is the label (case and surrounding spaces aside); null when that line
  is one of the listed labels (the value was empty), the text ends, or the
  label is absent. A longer line that only contains the word is not a label.
- `is_email(x)`: one plain address (not `Name <a@b>`, not a list).
- `unique_code(name, Customer.customer_code, 6)` (automations only):
  capitals and digits from the name (initials, then the first word to reach
  2; `XX` for a name with fewer Latin letters or digits, e.g. Chinese), at
  most 6, then `AC2`, `AC3`, ... while taken (checked against every record,
  not only those the role reads; 50 tries; one lookup). Deterministic for
  the same data. The field must be `unique: true`: on one server writes are
  made one at a time, so the code is checked and taken in one step. If a
  record with that code appeared in between (another process), `unique`
  refuses the create, the run fails, and "Run again" picks the next free
  code. `unique` is a check before the insert, not a database constraint,
  so two processes writing to one PostgreSQL database at the same instant
  could both keep one code (as for any `unique` field).

### Running once on existing records

An automation with `when: { created: true }` can be run once on the records
made before it: `keelson automation run-existing <name>`, `POST
/api/v1/automations/{name}/existing` with `{"after": "<id>", "limit": 200}`
(owner, page by page until `done`), or the MCP tool
`run_automation_on_existing`. Each record gets an ordinary queued run (so: as
the automation's role, `if` checked when it starts, each write audited as the
automation, "Run again" for failures, its own chain), keyed (automation,
definition fingerprint, record): repeating a page or the whole pass queues
nothing twice, and a changed automation can be run over them again. Runs show
`trigger: existing record` and `fired_by` the person; the reply counts this
pass's runs by status. Other triggers are refused: for them "would the
trigger accept this record" has no answer.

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
  automation whose move `set`s it, that writes a `type: user` field, or
  whose `create` target defaults a field to it unless the create's `data`
  sets that field (`created_login: "null"`: left empty; an automation may
  leave such a field empty on create even when its role may not write it).
- **Sharing on purpose.** `shares: [body, sender]` on an automation names
  fields of the entity that fired that it may copy into what it writes and
  branch on, although some readers of what it writes cannot read them. Only
  those fields are exempt from the copy and `if` checks; each must exist and
  be read by the automation. Change review adds an access-change line: "<name>
  now shares Mail.body and Mail.sender with everyone who can read the
  Customer and Contact records it creates or changes" (or "no longer
  shares"). The access overview (`GET /api/v1/access`) lists roles and
  entities only, not automations, so it does not show it.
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

Build → Automations (plan: `docs/plans/automation-admin.md`): each rule with its
run counts and pause, and the failed runs with the error, "Try the rule" and
"Run again". All of it is on REST (`GET /api/v1/automations`,
`GET /api/v1/automations/runs?status=failed`, `POST .../runs/{id}/retry`,
`PUT /api/v1/automations/{name}/paused`, `POST /api/v1/automations/{name}/try`)
and MCP (`list_automations`, `list_automation_runs`, `retry_automation_run`,
`pause_automation`, `try_automation`).

When a run ends as `failed` (after its retries), each owner gets a
notification, "<rule> failed on one <entity>", linking to `#/Automations`,
with the error cut to 200 characters (owners may read all data). Only the
first failure of a burst alerts: none while another run of the same rule is
still `failed`. The written steps for an AI client to find and fix a failed
rule are in `skills/keelson/SKILL.md` ("A rule failed").

## Not in version 1

Webhooks, email, notifications, calls to other APIs; `deleted` triggers;
writing to a linked record other than a `part_of` parent; copying a
quotation's lines into an invoice (roadmap item 3). Purchase approval's
"notify the approver" is a Task assigned to the approver until notifications
exist.

## Built so far

Finding records by a value, a step's own `if`, indexed computed fields and
running once on existing records (see above) were added for filing mail
(`docs/connectors.md`, "Filing mail").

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
