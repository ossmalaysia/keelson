# Contract tests and the dry run

An app's rules (automations with lookups, conditions and created records,
access rules, guards) can be checked in two ways without touching its data:

- **Contract tests**: cases kept beside the contract. Each starts from an empty
  database, loads some records, makes an action and checks what is true after.
- **The dry run**: what one automation would do to one real record, step by
  step, with nothing saved.

Plan: `docs/plans/contract-tests.md`.

## A case

Cases are YAML, in `tests/*.yaml` beside the contract. A file holds a list of
cases:

```yaml
- name: a mail from a known contact is filed to that contact's customer
  notes: optional words for the person reading it
  clock: 2026-12-04T09:00:00+08:00      # optional: the time the case runs at
  as: sales                              # optional: who makes the actions (default: an administrator)
  given:
    Customer: [{ id: c1, name: Example Trading, customer_code: EXT }]
    Contact:  [{ id: p1, customer: c1, name: Dana, email: dana@example.test }]
  when:
    create: { entity: Mail, as: connector, data: { sender: Dana@Example.test, subject: Hello } }
  expect:
    Mail: { customer: c1, contact: p1, filing: FILED }
```

### `given`: the records that exist first

Records by entity, loaded as `keelson import` loads them: as written, with no
rules, defaults or automations. `id` is the case's own name for the record
(`c1`), used in links (`customer: c1`) and in `expect`. Computed fields kept
with the record (`index: true`) are worked out after loading.

### `when`: one action, or a list

| Action | Example |
|---|---|
| create | `create: { entity: Deal, data: { name: Alpha }, name: d9 }` (`name`: what the case calls the new record) |
| update | `update: { entity: Deal, id: d1, data: { note: call back } }` |
| delete | `delete: { entity: Deal, id: d1 }` |
| a lifecycle move, by name | `move: { entity: Deal, id: d1, name: win }` (optional `data` for the move's inputs) |
| run a named view | `view: { name: pipeline_by_stage, as: { user: sam, roles: [sales] }, filters: { owner: sam } }` (optional `from`, `to`, `group`) |
| merge a duplicate | `merge: { entity: Customer, id: c1, drop: c2 }` (`id`: the record kept; runs the preview and its confirmation as the actor) |
| run an automation on a record | `run: { automation: big_note, id: d2 }` (any automation, whatever its trigger) |

Each action may say who makes it with `as:` (the case's `as:` is the default;
with neither, an administrator who sees and may do everything):

- a role name (`sales`, or `admin` if the contract declares it): a person
  holding only that role. A role the contract declares always wins over the
  word `connector`.
- `{ user: sam, roles: [sales, boss] }`: a named person with those roles
  (`user` fields and `user.name` in rules see `sam`).
  Add `via: mcp` (or `api`) for the same person acting through an AI agent's
  MCP (or REST) sign-in, so a rule such as `user.via == 'screen'` can be
  tested; `client: Hermes` names the agent for `current_client`.
- `connector`: the connector of an entity with `source:` (a synced Mail is
  made this way).

Each action goes through the app's real execution path and access rules. After
each one, every automation it set off, and every automation those set off,
runs to the end before the next action. When an action is refused, the
actions after it are not made.

### `expect`: what must be true afterwards

| Key | Checks |
|---|---|
| `<Entity>: { field: value }` | the record the last action on that entity acted on (created, changed, deleted, moved, or run on) |
| `<id or name>: { field: value }` | a record of `given` (its `id`) or made by a `create` with `name:` |
| `field: { other: value }` under a record | a link: the record it points at has these values (works for records an automation made, which have no name in the case) |
| `count: { Task: 2, Deal: { where: { stage: Won }, is: 1 } }` | how many records of an entity there are, optionally of those with these values |
| `refused: not_allowed` | an action was refused with this code (`not_allowed`, `guard_failed`, `read_only`, `invariant_failed`, ...) |
| `notified: [boss]` | a role (or a user) was sent a notification |
| `view: { rows: [{ status: OPEN, deals: 2 }], records: 2 }` | the last view action: rows in order, only written keys checked, with the same form value comparisons |
| `failed_runs: [broken]` | these automations' runs failed (any other failed run fails the case) |

Values compare as a form would: `100` is `100.0`; no value, `null` and `''`
are alike; ids may be written as the case's names. An action refused without
`refused:` fails the case, as does an automation run that failed without
`failed_runs:`.

### A view case

```yaml
- name: sales sees their pipeline
  given:
    Deal:
      - { id: d1, owner: sam, status: OPEN, currency: MYR, estimated_value: 100 }
      - { id: d2, owner: sam, status: OPEN, currency: MYR, estimated_value: 200 }
  when:
    view:
      name: pipeline_by_stage
      as: { user: sam, roles: [sales] }
      filters: { owner: sam }
  expect:
    view:
      rows: [{ status: OPEN, currency: MYR, deals: 2, value: 300 }]
      records: 2
```

Use the view and field names declared by your contract. Optional `from` and
`to` apply to its date field; `filters` contains its declared exact filters;
`group` names every group entry to drill into that group. A view withheld
from the actor returns 404: assert `expect: {refused: not_found}`. Invalid
view names, arguments and actor roles are rejected when the case is checked.
When several actions run views, `expect.view` checks the last view action.

## Running them

```
keelson test [files or folders] [--contract contract.yaml] [--json]
```

With no files, the `tests` folder beside the contract. Prints each case:

```
PASS  a mail from a known contact is filed to that contact's customer
FAIL  a contact form makes a lead
      - the Mail acted on: `filing` should be FILED, but is NOT_FILED
      - there should be 1 Customer records, but there are 0

1 passed, 1 failed
```

and exits 1 when any case fails. `--json` prints
`{passed, failed, results: [{name, passed, failures, refused, runs}]}`.

**It never touches the app's data.** Each case gets a new, empty SQLite
database in memory (the host's scratch factory; the runner refuses one that is
not empty), and is given no file store; `keelson test` opens no database at
all (no `--db`, no `DATABASE_URL`). Notifications and pushes are rows in that
scratch database, never delivered; no connector pulls and no outside service
is called. When the case ends the database is dropped, and the thread's time,
clock and audit context are put back.

**What a case cannot do:** call an outside service (a connector's records are
made with `as: connector`), keep a document's PDF (there is no file store: a
move that keeps one cannot store it, so do not test such a move), wait for a date trigger or a
schedule (set `clock` and `run:` the automation instead), sign in, or test
how the UI looks.

## Kept with the contract

The server keeps cases with each contract version (`_contract_versions.cases`):

- When the server starts, cases in `tests/*.yaml` beside the contract join
  the kept ones (a case of the same name is replaced).
- `keelson pull` writes to `tests/server.yaml` the kept cases that no other
  file in `tests/` has (a local file's case of the same name stays as it is);
  `keelson propose` and `diff` send the cases in `tests/` with the contract.
  A name may appear only once across the files, and once in a change.
- A proposed change runs its cases (or, if it brings none, the kept ones) on
  the proposed contract; the report has `tests: {passed, failed, results}` and,
  when any fail, a line first in `impact`: "1 of 3 contract tests fail on the
  proposed contract: ...". It warns; an admin decides. A change that brings
  cases replaces the kept ones when it is approved; its report names the kept
  cases it does not bring ("would be removed"). A change may bring only cases.
  A server that cannot make a scratch database (the Cloudflare Worker) reports
  `tests: { not_run: ... }` instead of failures. A new version keeps
  the cases of the one before; a rollback brings back the version's own.
- Saving or deleting a case makes no new contract version.

| Route | Scope | |
|---|---|---|
| `GET /api/v1/tests` | build | `{version, items: [case]}` |
| `GET /api/v1/tests/{name}` | build | one case |
| `PUT /api/v1/tests/{name}` with `{case}` | owner | save (checked first) |
| `DELETE /api/v1/tests/{name}` | owner | |
| `POST /api/v1/tests/run` with `{}`, `{names}`, `{case}`, `{contract}` | build | run all, some, an unsaved one; against a proposed contract |
| `POST /api/v1/tests/{name}/run` | build | run one |
| `GET /api/v1/contract` | build | also `cases` |
| `POST /api/v1/changes`, `/changes/validate` with `cases` | build | as above |

MCP: `list_tests`, `get_test`, `run_tests` (build); `save_test`,
`delete_test` (owner).

## The dry run

```
keelson automation try <name> <record id> [--contract contract.yaml] [--db ...] [--json]
POST /api/v1/automations/{name}/try   { "record": "<id>", "contract": "<YAML, optional>" }
MCP try_automation
```

One automation, one existing record (of any entity, a connector's included),
whatever the automation's trigger. It runs inside a database transaction that
is always rolled back, with no file store, so nothing is kept (kept computed
values the records lack, after an import, are worked out inside it too): no record,
audit row, run, notification or push. The reply is a trace: each `let` and
its value; the automation's `if` and its value; each step, run or skipped and
why, with its `if`'s value; each lookup (what was asked, which records matched,
what it gave); each create, update or move with its fields and values; each
notification it would send; how it ended; and `would_then_run`, the
automations its writes would set off (listed, not run). With `contract`, the
automation of a proposed contract is tried on the live records (its new tables
are made inside the same rolled-back transaction); the CLI tries the
contract file as proposed when it differs from the live one, and never loads
it into the database. Owner scope: the trace quotes stored values. Not on the
Cloudflare Worker (a write there cannot be undone).

### A trial as a case

```
POST /api/v1/automations/{name}/try/case   { "record": "<id>" }
MCP draft_test_from_trial
```

returns a draft case, not saved: `given` holds the record and the records the
run read (what its lookups matched, and the records those link to), with only
the fields a case needs; names (and each word of them, wherever it appears),
mail addresses, domains, phone numbers and ids are replaced by made-up ones,
the same real value by the same made-up one everywhere, so lookups still
match. `expect` is what the draft does in a scratch database;
`differences` lists where that differs from the dry run on the real record.
Show it to the person, then save it with `PUT /api/v1/tests/{name}`.
