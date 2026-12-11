# Keelson — Technical Specification v0

> Working name **Keelson** (placeholder). Open source, proposed licence Apache-2.0.
> Status: v0.1 draft (post-review, see Appendix A) · Owner: Jazz Tong · Anchor Sprint · 28 Nov 2026
> Read with `intents.md` (I-xx references). Normative words: MUST, SHOULD, MAY.
> Items marked **[DECISION]** are proposed choices open for review. Items marked **[VERIFY]** need a spike to confirm.

---

## Contents

1. Overview and scope
2. Glossary
3. Architecture
4. Contract model
5. Expression language
6. Runtime semantics
7. Storage
8. Identity and access
9. Surfaces: REST, MCP, webhooks
10. Built-in UI
11. Change management and hot reload
12. Build mode and AI
13. Explain and trace
14. Audit and observability
15. Environments, packaging, CLI
16. Extension points
17. Security and PDPA
18. Non-functional targets
19. Milestones
20. Risks and open questions

---

## 1. Overview and scope

Keelson is a contract-driven application engine. A **contract** declares an app's data, logic, policies, events and simple UI. The **engine** (one Rust binary) interprets the active contract at runtime and serves it through REST, MCP, webhooks and a built-in grid/form UI. AI extends the app by proposing contract changes; humans approve; the engine validates, migrates and hot-swaps.

### 1.1 v1 scope

| In v1 | Deferred |
|---|---|
| Contract format v1 (JSON Schema published) | Custom code (sandboxed WASM functions) |
| Engine: kernel, CEL expressions, ZEN decision tables, policies | MySQL / other engines |
| Postgres (cloud) + SQLite (local) storage adapters | Multi-region replication |
| REST + OpenAPI 3.1, MCP (stdio + streamable HTTP), webhooks | GraphQL |
| Local auth (owner token), OIDC token validation, API keys | Built-in identity provider |
| Roles, record-level and field-level policies, MCP scopes | Attribute-based field rules depending on record values |
| Change requests, dry run, approval, expand/contract migrations, rollback | Automatic cross-engine data migration |
| Build mode with AI (Claude default, provider-pluggable) | Visual drag-and-drop builder |
| Built-in UI: grid, form, record view, command buttons | Dashboards, charts, pages, theming |
| Templates + extension layers; CRM template | Template marketplace |
| Audit log, OpenTelemetry | |

### 1.2 Design constraints

- C1. Engine MUST be written in Rust and ship as a single self-contained binary per platform (fully static on Linux/musl; self-contained on macOS/Windows).
- C2. The same binary MUST run local and cloud profiles.
- C3. Approved contract changes MUST apply without process restart, except engine upgrades.
- C4. No surface (UI, REST, MCP, automation, Build tools) may bypass the kernel.
- C5. AI MUST NOT be able to apply a change without a human approval.

## 2. Glossary

| Term | Meaning |
|---|---|
| **Contract** | Versioned declaration of an app: entities, fields, computed fields, invariants, decision tables, lifecycles, commands, events, automations, views, policies, UI, tests. |
| **Layer** | A contract fragment. Effective contract = base template layer + zero or more extension layers, merged. |
| **Bundle** | Immutable, compiled, in-memory form of one contract version, ready to execute. |
| **Kernel** | The engine core that executes commands and reads under a bundle. |
| **Command** | Named business operation (e.g. `close_deal`). The only way to change data. CRUD is a set of generated default commands. |
| **Change request (CR)** | A proposed contract diff plus tests, migration plan, classification, validation results and approval state. |
| **Change class** | Risk classification of a CR: `ui`, `logic`, `additive`, `breaking`. |
| **Surface** | A way in: UI, REST, MCP, webhook delivery. |
| **Capability level** | `use` (operate) or `build` (change the app). |
| **Principal** | An authenticated actor: user, service account, or AI client acting on behalf of a user. |
| **Environment** | A named runtime: `local`, `preview/<cr-id>`, `staging`, `production`. Each has its own active bundle and storage binding. |
| **Storage profile** | Physical settings: provider, region, tenancy, encryption, retention. Not part of the contract. |
| **Trace** | Structured record of how a value, decision or denial was produced. |

## 3. Architecture

### 3.1 Component view

```
             ┌──────────────────── Surfaces ─────────────────────┐
             │  REST/OpenAPI   MCP (stdio|HTTP)   Webhooks   UI   │
             └──────────────────────────┬────────────────────────┘
                              Identity & Access
            (authn adapters · principals · scopes · on-behalf-of)
             ┌──────────────────────────┴────────────────────────┐
             │                    KERNEL                          │
             │  command executor · read planner · state machines  │
             │  CEL evaluator · ZEN decisions · policy engine     │
             │  invariants · tracer                               │
             └───────┬──────────────┬───────────────┬────────────┘
           Events/Outbox     Audit log     Change manager
           + Scheduler                     (CRs, dry run, approve,
                                            migrate, hot swap)
             ┌──────────────────────────┴────────────────────────┐
             │       Storage adapter trait · migration runner     │
             │            Postgres adapter · SQLite adapter       │
             └────────────────────────────────────────────────────┘
       Contract compiler (library, CLI, WASM) feeds bundles to every layer
       Build agent (AI loop) uses Build tools, never the kernel directly
```

### 3.2 Runtime model

- The engine **interprets** the contract. It does not generate and compile Rust per app.
- Each environment holds its active bundle in `ArcSwap<Bundle>`. A request loads the bundle once at start and uses it to the end (version pinning).
- The engine process is stateless apart from caches. All durable state is in the storage binding (data, contract versions, migrations history, outbox, audit, CRs).

### 3.3 Cargo workspace

```
crates/
  keelson-contract/   # types, parser, JSON Schema, layer merge, validation
  keelson-compiler/   # diff, classify, build Bundle, emit neutral SurfaceModel (no storage deps; WASM-buildable)
  keelson-plan/       # migration planning from diff + Dialect (depends on storage dialect, not WASM)
  keelson-expr/       # CEL wrapper, function library, SQL translation of filter subset
  keelson-decision/   # ZEN wrapper (decision tables, expressions; function nodes disabled)
  keelson-policy/     # policy model, row filters, field masks, scopes, enumeration-based policy analysis
  keelson-kernel/     # command executor, state machines, invariants, read planner, tracer
  keelson-storage/    # Storage trait, migration runner, postgres + sqlite adapters
  keelson-events/     # outbox, dispatcher, scheduler, webhook delivery
  keelson-changes/    # CR lifecycle, dry run, approvals, deploy phases, rollback
  keelson-auth/       # authn adapters: local token, OIDC/JWT validation, API keys
  keelson-api/        # axum REST surface; builds OpenAPI from SurfaceModel
  keelson-mcp/        # rmcp surface (stdio + streamable HTTP); builds tool registry from SurfaceModel
  keelson-build/      # Build tools + AI agent loop + provider trait
  keelson-ui/         # embedded static assets (TS/React renderer built separately)
  keelson-server/     # binary: profiles, wiring, health, graceful shutdown
  keelson-cli/        # init, validate, diff, propose, migrate, dev, export
ui/                   # TypeScript/React grid+form renderer (not Rust)
schema/               # contract.schema.json (published, versioned)
templates/crm/        # base CRM template layer + tests
```

### 3.4 Key dependencies [DECISION][VERIFY versions in spike]

| Concern | Crate / tool | Notes |
|---|---|---|
| Async / HTTP | `tokio`, `axum`, `tower`, `tower-http` | |
| MCP | `rmcp` (official Rust SDK) | stdio + streamable HTTP server transports |
| Expressions | `cel` (cel-rust, successor of `cel-interpreter`) | custom functions, public AST; **no decimal type, no type-checker, no trace hooks**: Keelson adds a decimal `Val` type, its own type-checker and AST-walk tracing |
| Decisions | `zen-engine` (GoRules, native Rust) | disable function (JS) nodes for determinism and sandboxing |
| Policy | in-house (CEL row filters + role/field tables) | Cedar evaluated and **deferred** (see §8.4) |
| SQL | `sqlx` (runtime queries, no compile-time macros) + `sea-query` | dynamic schema |
| Hot swap | `arc-swap` | |
| Serialization | `serde`, `serde_json`; YAML via `yaml_serde` (YAML Organization) or `serde-saphyr` | `serde_yaml` is deprecated; avoid `serde_yml` |
| Schema validation | `jsonschema` | validates contract against published schema |
| Auth | `jsonwebtoken`, `openidconnect`, `argon2` | engine validates tokens; IdP issues them |
| IDs | `uuid` (v7) | time-ordered primary keys |
| Money | `rust_decimal` | never floats for money |
| Observability | `tracing`, `opentelemetry`, `opentelemetry-otlp` | |
| Embedding UI | `rust-embed` | |
| Later: functions | `wasmtime` | fuel + memory limits |

## 4. Contract model

### 4.1 Files and layout

A contract is a directory (or a single merged JSON document in storage):

```
keelson.yaml            # app metadata, layer list, contract format version
entities/*.yaml         # one file per entity (fields, computed, invariants, lifecycle)
commands/*.yaml
decisions/*.json        # ZEN JDM documents
policies.yaml
automations.yaml
views.yaml
ui.yaml
tests/*.yaml
glossary.yaml
```

Authoring formats: YAML or JSON. Canonical stored form: **normalised JSON** (sorted keys) so diffs and hashes are stable. Every version has a content hash (`sha256`).

### 4.2 Top-level

```yaml
format: keelson/v1
app: { id: crm, name: "Acme CRM", description: "Sales CRM for Acme Trading" }
layers:
  - { id: crm-core, source: "template:crm@3.2.0" }
  - { id: acme, source: "./layers/acme" }
settings:
  currency_default: MYR
  timezone: Asia/Kuala_Lumpur
```

Every element (entity, field, command, rule, policy, view) MAY carry `description` and `why`. These are REQUIRED for elements created through Build mode, because AI relies on them to extend correctly.

### 4.3 Entities and fields

```yaml
entity: Deal
description: A sales opportunity with a company.
fields:
  name:        { type: text, required: true, max: 200, searchable: true }
  company:     { type: ref(Company), required: true, on_delete: restrict }
  amount:      { type: money, currency: MYR, required: true }
  probability: { type: percent, default: 10 }
  cost:        { type: money, currency: MYR, sensitive: true }
  close_date:  { type: date }
  owner:       { type: ref(User), default: "principal.user_id" }
  tags:        { type: list(text) }
  stage:       { type: state }        # bound to lifecycle (4.7)
```

**Type system v1**

| Type | Notes | Postgres | SQLite |
|---|---|---|---|
| `text` | `max`, `pattern` | `text` + check | `TEXT` |
| `long_text` | | `text` | `TEXT` |
| `int` | 64-bit | `bigint` | `INTEGER` |
| `decimal(p,s)` | p ≤ 28 (rust_decimal limit) | `numeric(p,s)` | `INTEGER` scaled by 10^s |
| `money` | `rust_decimal`; `currency:` a fixed code (`MYR`) or the name of an enum/text field of the same entity holding each record's currency | `numeric(19,4)` | `INTEGER` scaled by 10^4 |
| `percent` | 0–100 decimal | `numeric(7,4)` | `INTEGER` scaled by 10^4 |
| `bool` | | `boolean` | `INTEGER` |
| `date`, `datetime` | datetime stored UTC | `date`, `timestamptz` | `TEXT` ISO-8601 |
| `enum(a,b,…)` | | `text` + check | `TEXT` + check |
| `email`, `phone`, `url` | validated | `text` | `TEXT` |
| `ic_number` | **plugin** (`fieldtype:ic_number@1`): Malaysian NRIC, implies `pii` | `text` | `TEXT` |
| `ref(Entity)` | FK, `on_delete: restrict|cascade|set_null` | `uuid` FK | `TEXT` FK |
| `list(T)` | scalar lists only | `jsonb` | `TEXT` JSON |
| `json` | escape hatch, schema optional | `jsonb` | `TEXT` JSON |
| `file` | stored via file adapter | `jsonb` metadata | `TEXT` JSON |
| `state` | lifecycle-bound enum | `text` + check | `TEXT` |

**SQLite numeric storage:** money/decimal/percent are stored as scaled INTEGERs so comparisons, ORDER BY, SUM and CHECK constraints are exact (TEXT would compare lexically and SUM would fall back to floating point). The storage adapter converts at the boundary; overflow beyond i64 is a validation error. Property tests compare in-memory CEL, Postgres and SQLite results.

Field flags: `required`, `unique`, `immutable`, `searchable`, `indexed`, `pii`, `sensitive`, `default` (literal or expression), `retain` (duration), `was` (rename source, §11.3), `deprecated_alias` (§9.1).

| Field option | Applies to | Effect |
|---|---|---|
| `fill_from: wording.message` | Writable stored `text` | Fills empty text at creation using `message` on the record linked by `wording`. |
| `fill_from: { from: wording.message, when: "use_wording == true" }` | Writable stored `text` | Fills only when the expression is true. An object with just `from` has the same effect as the short form. |

`fill_from` follows exactly one `ref` to an existing stored `text` field. The
destination cannot use `compute`, `computed`, `numbering` or `write: []`. The
same copy-leak check as for other linked copies requires everyone who can
see the filled field to be able to read the source text and values named by
`when`. The checker validates the names in `when` and accepts only `from` and
`when` as object keys.

The create pipeline applies defaults, fills empty text, then checks required
fields, invariants, access on the result and stored rollups. An omitted, null,
empty or whitespace-only field can fill. A nonblank value takes precedence
and is kept verbatim. With the source link set and the destination empty,
`when` reads the new record after defaults and before any filling. Only
boolean `true` fills. A field still empty after this step must satisfy its
ordinary validation rules. Once stored, the text is ordinary editable record data.
Updates and imports never fill it, and later changes to the wording have no
effect on it. Ordinary creates, batch, automation and `create_from` saves
share this pipeline, including when run in an automation trial or contract test.

Blanks read the new record and its links, for example `{site.name|upper}`.
They use the document text formats and doubled braces for literal braces
(`{{example}}`). It is a single pass over the source wording. A blank cannot
read a value produced by another fill in that pass. The caller must be able
to set the destination and read the source record, the source field and
everything the condition and blanks read. Before storing text, Keelson
applies the same copy-leak rule to every blank's path from the new record
as it does to the source text. A field with `read: []` cannot be used even by
an all-data caller. A read refusal returns `403` naming only the destination
field, with a message that omits the path and value.
Missing paths, empty values and formats that leave a hole return `422` with
every unresolved blank. A fallback format does not make an empty underlying
value eligible for copying. `/meta` and MCP `describe_app` expose either form
of `fill_from`. OpenAPI exposes it as `x-fill-from` on the field schema.

- **`pii`** = personal data about an individual (PDPA): masked for roles without explicit access, never stored in audit values, masked in AI context, subject to retention and data-subject export/delete.
- **`sensitive`** = business-confidential, not personal (cost, margin): hidden from roles without access and excluded from AI context at `masked_sample` level, but not subject to PDPA workflows.
- **`file_kind`** (entity option): the name of an `enum` or `text` field of the entity whose value is the "document type" of each file the record holds, on the Files page and in `GET /api/v1/files` (`file_kind: kind` on a Document). Without it a record's files use the entity's title. The check refuses any other field type or an unknown field.
- **`code`** (text field with `unique: true`): `code: { from: name, length: 3, drop: [SDN, BHD] }`. On create, an empty value is filled with the first free code made from the `from` text field: its initials, then more letters of its words, exactly `length` characters (2–20), the trailing words in `drop` left off (a legal form), `X` for anything still missing; a taken code gets 2, 3, ... with the letters cut short to keep the length (`SK2`, `S10`). A value typed in is kept as typed; when it is taken, the `not_unique` refusal names the next free code for the record's name. When every code tried for the name is taken, the create is refused (`no_free_code`) and a code must be typed. A code field is never left empty (it counts as filled for numbering patterns), and the length is the contract's: the core fixes none.
- **`format: html`** (text field, stored or computed): the value is HTML, such as an email signature. Only the screen changes: the read view shows it rendered in a sandboxed frame (no scripts, no forms, no same-origin access; links open in a new tab), with a Source button for the markup as written; the form edits the markup in a text box with a live preview under it; a list cell shows its text without tags. The value is stored, checked, computed and served on REST and MCP exactly as written, so the AI agent reads and writes the markup itself.
- Use **`format: markdown`** on stored or computed text fields. The read view starts on Preview, with a Preview / Source control above the text. The form starts on Edit and offers a Preview option. List cells and phone cards show plain text. HTML tags appear as text. Image syntax shows its label with a link when the address uses `http:`, `https:` or `mailto:`, the supported link schemes. Storage, validation, computation, REST and MCP use the Markdown source as written.
- The contract accepts only `html` and `markdown` as formats for text fields.
- `unique` on a soft-delete entity compiles to a partial unique index (`WHERE deleted_at IS NULL`) on Postgres and SQLite.

System columns added by the compiler (not declared): `id uuid v7`, `created_at`, `created_by`, `updated_at`, `updated_by`, `row_version bigint` (optimistic concurrency), `deleted_at` (soft delete, when entity `soft_delete: true`, default true).

**Reserved identifiers:** names starting with `_` or `keelson_`, and SQL reserved words are rejected by the validator.

### 4.4 Relations

`ref(Entity)` declares many-to-one. One-to-many is the inverse and is exposed automatically (`Company.deals`). Many-to-many requires an explicit join entity (keeps the model explicit and migration-safe).

### 4.5 Computed fields

```yaml
computed:
  weighted_value: { type: money, expr: "amount * probability / 100", store: virtual }
  days_open:      { type: int, expr: "days_between(created_at, now)" }
```

- Expressions are CEL (§5), MUST be side-effect free, MAY reference fields of the same record and of `ref` targets one hop away (`company.tier`).
- `store: virtual` (default) evaluates on read. `store: stored` materialises a column, maintained by the kernel on write, backfilled on change. Stored computed fields MUST NOT depend on `now`.
- Filtering/sorting on a virtual computed field is allowed only if its expression is in the SQL-translatable subset (§5.4); otherwise the compiler requires `store: stored`.
- Implemented so far: every computed value is kept in the record's data when it is written; `index: true` on a computed field (`type: text` or `email`, an `expr` reading only the record's own stored fields, no `today()`/`now()`, no link, no rollup) makes that kept value an indexed, always-current column, so automations can `find` by it (§4.11). Records written before such a field existed, or before its expression changed, are worked out again when the contract loads (once per expression, remembered in `_stored_computed`; versions and audit untouched). Example: `email_domain: { type: text, expr: "domain(email)", index: true }`.

#### 4.5.1 Rollups

Cross-record aggregates maintained by the kernel, stored as columns:

```yaml
rollups:
  last_activity_at: { type: datetime, from: Activity.deal, agg: "max(created_at)" }
  open_task_count:  { type: int, from: Task.deal, agg: "count()", where: "status != 'done'" }
```

- `from: Child.ref_field` names the child entity and its `ref` back to this entity. `agg` ∈ `count/sum/min/max` (avg derived). `where` must be in the SQL-translatable subset and may only reference child fields.
- The kernel recomputes affected parent rollups inside the same transaction whenever a child is created, updated (relevant fields or the ref) or deleted.
- Adding a rollup is `additive` with a backfill step. Rollups are usable in expressions, filters and sorts like normal fields.
- Implemented so far: rollups are worked out from the children on every read. `store: true` (on `sum` of a stored number/money field, or `count`, with a `where` over the child's own stored fields only) keeps the total in `_rollup_values`, changed by the difference each child write makes inside its transaction; `min` adds a floor checked in the same `INSERT ... ON CONFLICT DO UPDATE ... WHERE value + delta >= min` statement (race-free across processes). Values are integers scaled by 10^6. Built once per definition when the contract loads (`_rollup_defs`) and after an import. Design: `docs/plans/stored-rollups.md`.

### 4.6 Invariants

```yaml
invariants:
  - id: won_needs_amount
    expr: "stage != 'won' || amount > 0"
    message: "A won deal must have an amount."
  - id: close_after_create
    expr: "close_date == null || close_date >= date(created_at)"
```

Checked by the kernel after every command, before commit. Where an invariant is in the SQL-translatable subset and only references its own row, the compiler ALSO emits a `CHECK` constraint (defence in depth). Cross-record invariants (e.g. "sum of line items = total") are kernel-only in v1.

### 4.7 Lifecycles (state machines)

```yaml
lifecycle:
  field: stage
  initial: lead
  states: [lead, qualified, proposal, won, lost]
  terminal: [won, lost]
  transitions:
    - { from: lead, to: qualified, command: qualify_deal }
    - { from: [qualified, proposal], to: lost, command: lose_deal }
    - from: proposal
      to: won
      command: close_deal
      guard: "amount > 0 && company.status == 'active'"
      roles: [sales, manager]
```

A `state` field can only change through a transition's command. Guards are CEL. Failed guard returns a structured error with trace (§13).

Keelson move guards can use `user.name`, `user.roles` and `user.via`. `user.via` is
`screen` for a browser session, `mcp` for any MCP request, `api` for REST using a key or an
OAuth token, or `system` for automations and connectors.
Permissions depend on the caller's identity, scope and roles. A move's `set:` can fill a user
field with `current_user` or `current_owner`, a text field with `current_client` (the agent's name: the registered OAuth `client_name`, the
API key's name, the automation or connector name, or null for a browser session; a label for
people only, never readable by a guard, because an OAuth client chooses its own name), a date with `today`, or a datetime with `now`. It can also copy
record values. `current_owner` follows the account behind a session or OAuth token
and the creator of an API key. The move is refused if the account is absent. API keys from
before this change and CLI-created keys have a null `created_by`.
When a move sets a field with `default: current_user`, a person can create the
draft with themselves as the default. Only the move can change the value.

A transition's `creates: [{ entity, data, for_each? }]` makes records in the move's
transaction, after the record is stored in its new state. Each `data` value is an
expression on that record (`id` is its id) or, with `for_each: { entity, via, where }`,
on each record of `entity` whose ref `via` points to it and for which `where` holds
(at most 200). Each record goes through the normal create pipeline as the caller, so
access, defaults, numbering, invariants of it and its `part_of` parents, and automations
apply; any refusal refuses the whole move with the created record's error, prefixed with
the move name. Locks of the moving record do not apply to records it makes; all other
locks do. The caller must be able to read every linked line, checked before
the filter runs. An unreadable line or a hidden value used by `data` or `where`
refuses the whole move with `403`. The contract check also refuses expressions
that expose values or determine which records exist for readers who cannot
read the source values. A create
with a status, or a server whose writes are not transactional (Cloudflare Worker), returns
`409 creates_unavailable`. See [Moves that make records](plans/move-creates.md).

#### 4.7.1 Connectors

`source:` names a connector that fills an entity. `from:` maps its read facts to read-only
fields. On an entity with `send:`, `from:` can also map the send results `error`, `sent_at`
and `internet_message_id`. `to:` maps stored or computed fields to send inputs and requires
`send:`. See [Connectors](connectors.md#sending) for the fact types.

A sending entity names the connector, a named `on` move, the `sent`, `failed` and `unknown`
states under `results`, and the `part_of` recipient entity and its address and kind fields.
Optional `cc_fields` lists email fields on the sending record. The move's save creates
a queue row in the same transaction. The native worker claims attempts, checks the mailbox
against the connector's `send_from` list and records the result through a normal lifecycle
move. Each result needs a move from the queue move's target that allows `connector`.
The `unknown` state also needs explicit moves to the `sent` and `failed` states that allow
`connector`, so the worker can record the outcome of a later lookup. The lifecycle holds
status, and result moves still obey guards and locks.

`GET /api/v1/connectors` and MCP `connector_status` include `jobs` for admins.
`GET /api/v1/connectors/jobs` returns that same block on its own.

| `jobs` field | Value |
|---|---|
| `state` | `running`, `stalled`, or `not_started` |
| `last_tick` | When the worker last finished a tick, in Unix milliseconds, or `null` |
| `interval_seconds` | Normal time between ticks, `30` |
| `stalled_since` | The last finished tick's time, or the worker's start time if no tick finished, in Unix milliseconds. `null` while healthy |
| `last_error` | `{message, at}` from the latest tick error or panic. `at` is Unix milliseconds. `null` until an error has been recorded |
| `restarts` | Number of replacements for an exited worker since the server started |
| `disk_free_bytes` | Space available to the server on the data directory's filesystem, when measurable |
| `queue` | `{waiting, oldest_at}` for send attempts in `queued` state only. `oldest_at` is an ISO timestamp or `null`. A `null` count means the queue could not be read |
| `rows` | One `{kind, entity, last_run, next_run, status}` per `send` or `sync` job. Dates are ISO timestamps or `null`. Status is `ok`, `overdue`, `stalled` or `waiting`. Send rows give a `waiting` count. Sync rows with `enabled: false` have no run scheduled |

Every 30 seconds a watchdog checks whether the next tick is more than
120 seconds overdue or the active tick has been running for more than 10 minutes.
If no next tick is scheduled and none is active, the watchdog uses 30 seconds
after the last finished tick or, before the first tick, after the worker starts.
Panics, contract read errors, and send worker errors, including failure to open
its database, back off from 30 seconds to at most 5 minutes. A tick without
those failures resets the delay. Connector sync errors are recorded as
`last_error` and follow the connector's own retry schedule.
The watchdog replaces an exited worker and queues one admin notification per
stall or recovery. Failed notification writes are retried.

Admin-only `POST /api/v1/connectors/jobs/restart` and MCP `connector_restart_jobs`
return `{requested, respawned}`. An existing worker wakes early or runs the
requested tick after the active one. An exited worker is replaced. Without a
native worker on `keelson serve`, the action returns 409. The restart needs
owner scope, as with `connector_sync_now`. An admin's Build-scoped OAuth grant
can read `jobs`, and an owner-scoped key can also restart over the server's MCP
connection. Diagnostic values are computed by the server.

`GET /api/v1/records/{Entity}/{id}` and MCP `get_record` return `$sending` with
`stalled_since` (Unix milliseconds) and the record's own approval timestamp
`queued_at` (ISO) while its latest send attempt is queued and
the worker is stalled. The caller must be allowed to read the record and its
lifecycle field. These fields carry no worker error, disk size, or queue count.

`GET /api/v1/meta` marks each sending entity with `sends: true`.
`GET /api/v1/records/{Entity}/{id}/email` and MCP `preview_email({entity, id})`
need use scope or higher. They return `from`, `from_name`, `to`, `cc`, `subject`,
`text`, `html`, `attachments: [{name, mime, size, url, from}]`, `reply`, `problems`, `stage`,
`error` and `sent_at`. Size is in bytes. `url` is where the caller opens that file
(`/api/v1/files/{id}`, or the kept version under `/api/v1/documents/...`), given only
after the file was read as the caller; `from` is the label of the field it comes from.
The screen lists every attachment this way, and a PDF opens in its viewer. The preview uses the worker's message
builder and the caller's read access, including for files, kept documents and
quoted mail. It returns 404 for a non-sending entity or an unreadable record.
Build problems leave the readable parts in the response. Previewing has no write
effect and uses the intended recipients even on test servers.

The inbox includes `subject` on sending records. An email log item from
`GET /api/v1/connectors/{Entity}/sends` or MCP `connector_sends` includes the
record's `label` when available and readable.

For `on: queue` and `results: { sent: Sent, failed: Failed, unknown: Unknown }`, the lifecycle
can declare these transitions.

```yaml
transitions:
  - { name: queue, from: [Draft], to: Sending }
  - { name: sent, from: [Sending], to: Sent, roles: [connector] }
  - { name: failed, from: [Sending], to: Failed, roles: [connector] }
  - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
  - { name: recovered_sent, from: [Unknown], to: Sent, roles: [connector] }
  - { name: recovered_failed, from: [Unknown], to: Failed, roles: [connector] }
```

A server without `--production` delivers only to the configured `KEELSON_SEND_REDIRECT` address.

The build scope can read the paginated send log through
`GET /api/v1/connectors/{Entity}/sends` or MCP `connector_sends`. The log holds attempt
metadata and errors. The record keeps the latest applied result.

### 4.8 Decision tables

Stored as GoRules JDM JSON in `decisions/`. Referenced by name from expressions: `decide('discount_approval', {discount: input.discount, tier: company.tier})`.

```
decisions/discount_approval.json   (JDM: decision table node)
  inputs: discount (percent), tier (enum)
  hit policy: first
  rows:
    discount <= 10            → { approval: "none" }
    discount <= 15            → { approval: "manager" }
    discount > 15, tier == gold → { approval: "manager" }
    discount > 15             → { approval: "owner" }
```

Rules:
- JDM **function nodes and HTTP nodes are rejected at validation** (no embedded JS, no network). zen-engine still links its JS runtime (rquickjs) and HTTP client; there is no feature flag to remove them, so binary size and WASM builds are affected (measured in M0) and the decision loader only accepts validated documents.
- Decision tables use ZEN's own expression language for cell conditions, so decisions are **never SQL-translatable**: `decide()` is not allowed in view/policy `where` filters or filterable computed fields.
- **Evaluation order:** zen evaluation is async and CEL functions are sync, so the compiler **hoists** every `decide()` call: decisions are evaluated first (inputs must be computable without other decisions; depth 1), results are bound as variables, then the CEL expression runs.
- Each decision MUST have tests (§4.13). Decisions are pure.

### 4.9 Commands

```yaml
command: close_deal
on: Deal
description: Mark a deal as won with the final agreed amount.
input:
  final_amount: { type: money, currency: MYR, required: true }
  note:         { type: long_text }
precondition: "self.stage == 'proposal'"
effects:
  - set: { amount: "input.final_amount", stage: "'won'", close_date: "today" }
  - create: { entity: Activity, values: { deal: "self.id", kind: "'won'", note: "input.note" } }
emits: [DealWon]
confirm: false          # true → MCP elicitation / UI confirm dialog
idempotent: true        # requires Idempotency-Key on REST/MCP
```

**Effect types v1:** `set` (fields on target), `create` (record of any entity), `update` (by id expression), `delete` (soft unless entity disallows), `transition` (lifecycle), `call` (another command, max depth 3), `require_approval` (§4.9.1).

Generated default commands per entity: `create_<entity>`, `update_<entity>`, `delete_<entity>`. They can be disabled or restricted by policy. `state` fields are excluded from `update_*`.

#### 4.9.1 Approval-gated commands

```yaml
command: apply_discount
on: Deal
input: { discount: { type: percent, required: true } }
effects:
  - require_approval:
      when: "decide('discount_approval', {discount: input.discount, tier: self.company.tier}).approval != 'none'"
      approver_role: "decide('discount_approval', {discount: input.discount, tier: self.company.tier}).approval"
# compile-time check: every possible output value of the decision's `approval` column (other than "none")
# must be a defined role
  - set: { discount: "input.discount" }
```

If approval is required, the command is persisted as a **pending operation**, an `ApprovalRequested` event is emitted, and effects run when an approver approves (re-validating preconditions and invariants against current data).

### 4.10 Events

```yaml
events:
  DealWon:
    version: 1
    payload: { deal_id: id, amount: money, owner: ref(User) }
```

- Every committed command emits declared events plus system events (`<Entity>Created/Updated/Deleted`). Events are written to the outbox in the same transaction (§6.4).
- Envelope follows **CloudEvents 1.0**; `type` = `keelson.<app>.<Event>.v<version>` (e.g. `keelson.crm.DealWon.v1`). Extensions: `keelsoncontracthash`, `keelsonprincipal` (and `keelsontenant` when multi-tenancy arrives).
- **Payload compatibility:** adding an optional payload field is `additive`. Removing/renaming a payload field or changing its type is `breaking` and MUST bump `version`; the engine then emits **both** versions until the old one's sunset date (declared in the CR), so webhook consumers can migrate.
- Each outbox row stores the payload schema version it was created with; it is delivered as created, never re-shaped.

### 4.11 Automations

Implemented in version 1 (internal actions only); the design and its review are in `docs/design-automations.md`.

```yaml
roles:
  ops_bot: { title: Automations }        # run_as must name a declared role
automations:
  won_followup:
    title: Follow up a won deal
    run_as: ops_bot
    when: { entity: Deal, moves: { to: Won } }
    if: "amount > 50000"
    do:
      - create: { entity: Task, data: { deal: "id", title: "'Kick-off for ' + name", due: "add_days(today(), 7)" } }
```

- **Triggers** (`when`): `entity` plus exactly one of `created: true`, `changed: [fields]` (stored fields of an update; `true` for any), `moves: <name>` or `moves: { to: <state> }`. Or `date: <date|datetime field>` with `before`/`after: Nd|Nh|Nm`: due at the field's moment (a date is 00:00 in `app.timezone`) plus or minus the offset, once per record per date value.
- **Schedules**: `every: hourly | daily at HH:MM | weekly on <day> at HH:MM` (app time) with `for: { entity, where }` in place of `when`; each slot queues a run per record `where` holds for.
- **`if`**: checked when the run starts, against the record as it is then; not true → `skipped`.
- **Actions** (`do`, in order): `update: { set }` on the record, `update: { record: <part_of ref>, set }` on its parent, `move: <name>` (optional sibling `record: <part_of ref>`), `create: { entity, data }`. Every value is an expression (§5) worked out on the record that fired, lookups included. Each action sees the record as the actions before it left it.
- **A step's own `if`** (a sibling of the action, not inside a `for_each`): worked out on the record as the earlier steps left it; not true → the step is passed over (it still counts as made) and the run goes on.
- **`for_each`**: `{ entity, via, where, do }` reaches records by a ref back to
  the firing record. `from` can start at a ref of the firing record, and
  `via` can follow up to two refs. For peers, use `{ entity, same, where, do }`
  with the same entity as the firing record and a non-empty list of distinct
  stored fields in `same`. Each field must equal the corresponding non-null
  stored value on the firing record. File fields are excluded, as is the
  firing record itself. `same` cannot be combined with `via` or `from`.
  In the optional peer `where` only, read the firing record's stored fields
  as `trigger.<field>`. The name `trigger` is reserved in this scope.
  Actions run on the reached record as `run_as`. The same limit of 50
  readable records after `where` filtering, per-record transaction, chain limits,
  refusal handling, retries and dry run apply to both forms. Workers continue
  a partial record from the next action when they cannot undo its writes.
  Contract checks cover what a write can reveal through `same` and `where`.
  Peer and direct linked notifications require read access to both records
  and the values that decided the notification, including the step's `if`
  and every field named by the automation's `when.changed`.
- **Finding records by a value** (only in an automation's `if`, a step's `if` and `update`/`create` values; not in a schedule's `for.where`, a `for_each`, or an automation that sends notifications): `find(Entity, field, value)` is the id of the one record whose `field` equals `value`, null when none or several match; `find(Entity, field, value).other` is the one value of `other` among the matching records that have one, null when none or they differ; `count(Entity, field, value)` is how many match. Use numbers for `number` and `money` fields, and text for other fields. A list matches any of its values. Text is ignored on number and money fields. An `email` field is compared ignoring case and surrounding spaces; other text exactly. They read as the automation's role: a record or field it may not read is not found. The field must be indexed (`index: true`, `unique`, `searchable`, a `ref`, or an indexed computed field, §4.5); one lookup reads at most 200 records and matches at most 50 values (past either, null), and one run makes at most 20 lookups (past that, the run fails). A value found and stored in a field (or deciding an `if`) must be readable, entity and field, by every role that can read where it lands (`access::find_leak`; a `where` limiting which records they read is not required).
- **Named values**: `let: { name: expression }` on an automation, worked out once per run (start of the run, in order, later names may use earlier ones), readable in `if`, step `if`s and step values; names may not hide a field of the triggering entity, an `as:` name or a built-in; lookups in a `let` count once; for leak checks a name counts as the fields it reads.
- **A name for a made record**: `create: { entity, as: <name>, data }`; later steps read `<name>.id` and `<name>.<field>` (as the role may read it). A create step passed over by its `if` (or not reached yet) leaves the name a record with no values (`lead.id` is null). The name is kept with the run (`_automation_runs.named`), so "Run again" after a later step failed still knows the record. Not inside a `for_each`; not in the automation's own `if`.
- **`unique_code(name, Entity.field, max)`** (automations only): a code of capital letters and digits from `name` (initials first, then more of the first word to reach 2; `XX` when the name has fewer Latin letters or digits), at most `max` (2 to 20) characters, with 2, 3, ... after it while taken (among all records, whatever the role reads; at most 50 tries, one lookup). The field must be `unique: true`. On one server, writes (and so runs) are made one at a time, so the code is checked and taken in one step and never repeats; a create refused by `unique` (a record added in between by another process) fails the run, and "Run again" makes the next free code. Like every `unique` field, it is a check before the insert, not a database constraint: two processes writing to one PostgreSQL database at the same instant could both keep one code.
- **Run once on existing records**: `POST /api/v1/automations/{name}/existing` (owner) with `{"after", "limit"}`, the MCP tool `run_automation_on_existing`, or `keelson automation run-existing <name>`: an automation with `when: { created: true }` gets an ordinary queued run per existing record, a page at a time by id, keyed (automation, definition fingerprint, record), so a page or the whole pass can be repeated without running anything twice; a changed automation can be run over them again. Runs show `trigger: existing record` and `fired_by` the person; each starts its own chain.
- **Who acts.** `run_as` (required) names a declared role. The actor is `automation:<name>` holding only that role: no account, not an admin. Validation refuses an automation that writes a `type: user` field, makes a move whose `set` uses `current_user` or `current_owner`, or creates a record with a `default: current_user` field its `data` does not set (`"null"` leaves it empty, allowed on create even where the role may not write the field).
- **`shares: [fields]`**: fields of the triggering entity the automation may copy into what it writes and branch on although some readers of what it writes cannot read them; only those are exempt from the copy checks, each must exist and be read by it, and change review reports it as an access change ("<name> now shares Mail.body with everyone who can read the Customer records it creates or changes").
  In a peer loop, `shares` covers the firing record's fields read by `same` or directly as `trigger.<field>` in `where`.
  The peer's own fields are still checked, including its value of a `same` field.
- **Through the kernel.** Each action is an internal request through `route`/`handle`: defaults, blocked writes, read checks, field and entity access, guards, `roles:` on moves, invariants, `part_of`, numbering, document freezes and locks all apply. A refused action fails the run; it is never forced (C4).
- **Checks when proposed**: unknown entity/field/move/state, expressions that do not parse, `run_as` not declared, `record:` not a `part_of` field, the `current_user` cases, and a value copied to a field some of whose readers could not read it at its source (`access::copy_leak`, the same rule as `lookup_leak`). Change review lists each automation added, changed or removed, and flags a new or changed `run_as` as an access change.
- Runtime: §6.4 (queue), §6.5 (runner). Automations can make a send move under the ordinary move checks. Writes can reach the firing record, its `part_of` parent, records selected by a `for_each` or a new record. The automation runtime does not provide direct webhooks, calls to other systems or `deleted` triggers.

### 4.12 Views

A top-level `views:` map defines named summaries and calendars over the records
this person may read. The AI agent can draw charts from summary results.

```yaml
views:
  pipeline_by_stage:
    label: Pipeline by stage
    description: Open deals by status, excluding LOST and NOT_A_DEAL.
    on: Deal
    where: "!(status in ['LOST', 'NOT_A_DEAL'])"
    date: closed_at
    filters: [owner, customer]
    group_by: ["month(closed_at)", status, currency]
    measures: { deals: "count()", value: "sum(estimated_value)" }
    sort: -value
    limit: 100
```

- The view name and each measure name must match `[a-z][a-z0-9_]*`.
- `label` defaults to the name; `description` is optional text explaining the number.
- `on` names an entity. `where` is an optional expression over its own stored or
  computed fields, including `created_at` and `updated_at`. Link paths such as
  `customer.name` are not allowed. Ordinary expression functions work, including
  `today()` and `now()` with the engine clock. Only an exactly true result counts;
  nulls and evaluation errors do not.
- `date` optionally declares a date/datetime field (or `created_at`/`updated_at`)
  for caller `from`/`to` bounds. Bounds are inclusive; a plain date on a datetime
  uses the whole local day in `app.timezone`.
- `filters` optionally lists stored text, enum, ref, user, email or bool fields
  callers may filter by exact value. Values are bound through the list pipeline;
  unknown arguments are errors. Callers cannot submit expression text.
- `group_by` optionally lists own non-file fields, or `month(f)` / `day(f)` of
  date/datetime fields. No groups means one row of totals, including a zero count
  when nothing matches. Null is its own group. Buckets are `YYYY-MM` / `YYYY-MM-DD`,
  in `app.timezone` for datetimes; date fields keep their calendar date. Empty
  months are absent. Ref groups use ids and add `<field>_label` only when the list
  pipeline supplies an access-checked label.
- `measures` is a nonempty map of `count()` or `sum(f)` where `f` is an own number
  or money field. Sums round each value to cents before adding, then divide by 100.
  Null/non-number values are skipped. Every row has `<measure>_empty`, counting
  records without a numeric value (`count()` always has zero empty values).
- `sort` names a group entry or measure; prefix `-` for descending. Numbers sort
  numerically, text lexically, nulls last. Without it, group keys sort ascending.
- `limit` is 1–1000 groups, default 100. `groups_total` reports the full group count;
  `truncated` says whether groups were cut.

**Currency:** if a money field has `currency: currency` (a field rather than a
fixed code such as `MYR`), each sum must include that field in `group_by`, or pin it
with `currency == 'MYR'` at the top level of an `&&` chain in `where`. An `||` or
negated equality does not pin currency. Never add different currencies together.

**Access:** the runner reads exclusively through the ordinary list pipeline, with
row access and computed-field checks. A view is withheld (404 and absent from
`list_views` and the served contract) if its entity cannot be read or its `where`,
groups, date or filters reveal a hidden field. Hidden sum measures have
`hidden: true` in result metadata and no row values; their definitions are removed
from the served contract. Sorting by a hidden measure with a limit withholds the
view; this includes the default limit. `/api/v1/meta` and MCP `describe_app` never
show a withheld view's definition.

**REST and MCP:** `GET /api/v1/views` returns `{items: [...]}`;
`GET /api/v1/views/pipeline_by_stage?from=2026-11-01&to=2026-11-30&owner=alice`
runs it. MCP offers read-only `list_views` and
`run_view {name, from?, to?, filters?: {}, group?: {}}` to signed-in users (`use`
scope). The result includes `name`, `label`, `description`, `on`, `where`,
`date: {field, from, to}` (or null), `filters_applied`, `timezone`, UTC `as_of`,
`group_by`, `measures: [{name, of, hidden?}]`, `rows`, `records`, `groups_total`,
and `truncated`. More than 20,000 readable records after caller date/exact filters,
before `where`, returns 422 `too_many_records`: narrow with `from`/`to`.

For drill-down pass `group` with every group entry as written, for example
`{"month(closed_at)": "2026-11", "status": "OPEN", "currency": "MYR"}`.
REST uses `group.month(closed_at)=2026-11&group.status=OPEN&group.currency=MYR`
(URL-encode keys and values). It returns `{records: [ids], truncated}` with at
most 500 ids. REST group values accept JSON scalars: `null`, `true`, and numbers
keep their type; quote strings such as `"123"` or `"null"` to distinguish them.

When **the owner asks for a number**:
1. Call `list_views` and choose a fitting definition.
2. Call `run_view` with the period and exact filters. If no view fits, use
   `summarize` with structured filters and groups. If the question cannot be
   expressed by a summary, use `list_records` and page through all results
   before computing a total.
3. Answer with the definition (`description`/`where`), period, separate numbers
   per currency, and `_empty` counts. Explain truncation. Draw charts yourself.

**Calendar views**

```yaml
views:
  schedule:
    label: Schedule
    on: Entry
    where: "state == 'ACTIVE'"
    layout: calendar
    calendar:
      date: starts_on
      end: ends_on
      lane: resource
      colour_by: [project.state, kind]
      label: [project.title, kind]
    filters: [resource, kind]
    limit: 500
```

- `layout: calendar` and the `calendar` map are required together. The map
  accepts the five keys shown above. `date` is required and `end` is optional.
  Each names an own date or datetime field. An optional top-level `date` must
  equal `calendar.date`. Summary views require `measures`. Calendars reject
  `group_by`, `measures` and `sort`. Ad-hoc `summarize` rejects both
  `layout` and `calendar`.
- `lane` is optional and names an own stored ref, enum, text, user, email or
  bool field. Optional `colour_by` and `label` each take a path or a list of
  one to three paths. A path can read an own stored or computed non-file
  field, or follow one stored ref to a stored non-file, non-ref field. An
  own ref in `label` uses the linked record's label. `colour_by` rejects
  own refs.
- Pass both `from` and `to` as inclusive `YYYY-MM-DD` dates in
  `app.timezone`, with `from` on or before `to`. With neither bound the
  engine clock supplies the current local month. The range includes records
  with an overlapping span. An end before the start is treated as missing.
  Declared exact filters and `where` also apply. `group` is refused.
- A calendar is withheld if its entity is unreadable or `where`, a filter,
  `date`, `end` or `lane` uses a hidden own field. Unreadable colour and
  label paths are omitted from discovery, the served contract and results.
  This includes a hidden field, a hidden ref, an unreadable target entity
  or a hidden target field. Each linked record must also pass row access.
  The first non-null, non-empty value wins. Trying the next path lets a
  record with a missing or unreadable link show a fallback value.
- `list_views` returns `layout: calendar`, the readable `calendar` block,
  `date` set to its date field and empty `group_by` and `measures` lists.
  A run returns `name`, `label`, `description`, `on`, `where`, `layout`,
  `calendar`, `date: {field, from, to}`, `filters_applied`, `timezone`,
  UTC `as_of`, `rows`, `colours`, `records`, `limit` and `truncated`.
  Colour and label paths in discovery and run metadata are lists when present.
- Each row contains `id`, the stored `date` and `end`, and local
  `day` and `end_day` as `YYYY-MM-DD`. With a missing end, `end` is null
  and `end_day` equals `day`. `lane` is the raw value. For a ref,
  `lane_label` is the access-checked record label or null. Other lanes
  use the value itself. `colour` and `label` hold the chosen values.
  `colour_field` and `label_field` give their paths. Missing values and
  paths are null.
- Rows sort by date, end, lane label and id before the limit of 1–1000 rows
  (default 500). `records` gives the full match count and `truncated`
  flags omitted rows. The 20,000-record cap applies to the combined date and
  overlap reads before `where`. The `colours` legend lists
  `{field, value, index}` for readable enum paths in path and declared value
  order, starting at index 0 and staying stable even when there are no rows.

For a calendar request, the AI agent should choose a calendar from
`list_views`, then call `run_view` with `from`, `to` and any declared
filters. State the returned period and say when `truncated` is true. A null
label means the label is unavailable to this person. The linked record may
exist and be unreadable.

**Ad-hoc summaries:** MCP `summarize` and `POST /api/v1/summarize` (use scope)
accept `{entity, filters: [{field, op, value}], group_by: [...], measures:
{name: "count()" | "sum(f)"}, sort?, limit?}`. Filters are optional; an empty
`group_by` returns totals. Operators: `eq`, `in` (1–50 scalars), `from`, `to`,
and `is_null` (value `true`). No caller expression text or `where` is accepted.
The same validation, access, cents, `_empty`, timezone, cap, labels, sorting
and truncation rules as named views apply. Hidden and unknown fields both
return 400 `unknown_filter` / "not a field"; an unreadable entity returns 404.
Summing money with a currency field requires that field in `group_by` or an
`eq` filter on it. List filter rules apply: `in` works on text, enums, refs,
users and email, and values must be non-empty and contain no commas; ranges
work on dates, datetimes and numbers.

Every summary row includes `list_filter`, a URL-encoded list query string
combining the spec's filters and the group's values. `month(f)` becomes
`f.from=YYYY-MM-01&f.to=<last day>`; `day(f)` uses that day for both bounds;
null uses `f=`. Pass it to the entity's list endpoint to see the records
behind the count. Repeated keys are intersected, so existing bounds remain
in force.

Change review reports views added, changed or removed. For each added or
changed view it reports each role's access: the whole view, without named
measures, or nothing (withheld), marked as access changes.

Contract cases support `view: {name, as: {user, roles}, from?, to?, filters?,
group?}` and `expect: {view: {rows: [...], records: N}}`. The last view result
is checked in row order, only for keys written, with the usual form value
comparison. A withheld view can be tested with `refused: not_found`.
See `docs/contract-tests.md` for a complete example.

#### 4.12.1 Related records

`related:` on an entity declares sections that a record's page shows: the
records of another entity that link to it. Nothing is stored; each section
is a saved query run when asked, through `listing::list` as the caller.

```yaml
Customer:
  related:
    contacts: { title: Contacts, entity: Contact, via: customer }
    unpaid:   { title: Unpaid invoices, entity: Invoice, via: customer, where: "status == 'ISSUED'", sort: -issued_at, limit: 10 }
```

| Key | Meaning | Checked |
|---|---|---|
| name | the map key | `[a-z][a-z0-9_]*`, unique on the entity (a YAML key written twice is refused) |
| `title` | heading; default the name | text |
| `entity` | the entity listed | must exist |
| `via` | its `ref` field that points at this entity | a `ref` to this entity; direct links only; not named `q`, `sort`, `limit`, `offset`, `fields` or `labels` (words of the list's query) |
| `where` | expression over the listed entity's own fields and computed values | parses, own fields only, known functions; a warning when it cannot run as list filters or uses a computed value |
| `sort` | one own field, `-` for descending; default `-created_at` | own, not a file |
| `limit` | rows shown on the record's page; default 5 | 1–100 |
| `timeline` | in place of `entity`/`via`/`where`/`sort`: a list of sources merged newest first | 1–10 sources, one per entity; the section then takes only `title`, `timeline`, `limit` |

A timeline source has `entity`, `via` and `where` as above, `at` (a stored
`date` or `datetime` field; `created_at`/`updated_at` are refused because
they carry milliseconds, and so is a field named like a word of the list's
query), and optional `title`, `text` (fields of the
entity, not files) and `direction` (an enum field).

**Timeline order.** Each item has a moment: a `datetime` as stored (UTC,
`YYYY-MM-DDTHH:MM:SSZ`), a `date` as that day at 00:00 in `app.timezone`.
Items run by (moment, entity name, id) from last to first, each compared as
text byte by byte. This one order is used to merge, to cut pages and in the
cursor. Every write keeps a datetime in that form; a value written straight
to the database in another form is placed by its text, and a walk still
shows each item once and ends. The cursor's moment is taken back as any
text, since it is whatever a stored value gave.

**Timeline paging.** By cursor, because a merged list cannot skip fairly.
`next_cursor` is the last item's (moment, entity, id), as JSON text the
caller passes back unchanged. For each source the engine turns the cursor
into a keyset on its own field: a datetime source continues after (moment,
id) when it is the cursor's entity, at or before the moment when its name
sorts before the cursor's entity, strictly before it when after; a date
source does the same with the cursor's local day when the moment is that
day's 00:00, and otherwise takes that day and every earlier one. Each source
reads at most `limit` records strictly older by index (`via = id`, `at`,
then `id`; `keelson validate` warns when `at` has no `index: true`, and
each page then reads the linked records), the pages are merged and the first
`limit` kept. Every page after the first costs the same, and records added
while paging neither repeat nor drop an item.

**Timeline counts.** Only the first page (no cursor) has them: `total` is
the sum of one count per source of the records with `at` set (so it agrees
with the pages); `left_out` the sum of those with no `at` (null or empty).
Each source's page and both counts come from one list call; later pages
skip the counts, so a role with a row rule (whose every counted list is
checked again in full) pays for that once per timeline, not per page. A
source whose `where` cannot be said as list filters reads its linked
records once per page to filter, count and page.

**Keyset lists (engine).** `listing::list_with(…, Some(&Seek))` is the
ordinary list with keyset paging, for callers inside the engine (never a
query word): only records with a value in the sort field, ties broken by
`id` in the sort's direction, `after: (value, id)` strictly after it, and
`next_after` when more follow; `total` counts every record with a value
wherever the page starts and `missing` those without one. `uncounted: true`
leaves both out (no count queries, no access re-count). The SQL path (an indexed sort field) and the
reference implementation (`reference_with`) give the same answers; any
other sort is paged after reading the rows.

**Execution.** A plain section is the list `?{via}={id}&sort={sort}` plus
`where`. `field == 'text'` and `field in [...]` on text-like fields, joined
by `&&`, become list filters (database, exact count by index); any other
`where` is evaluated on the list's own rows (exactly true counts; more than
20,000 linked records is 422 `too_many_records`, read in one list call that
stops one past the cap). In the all-sections answer a section that fails
this way has `error: {code, message}` and no items; the others still show.
Paging is `limit` (default
20, at most 100) and `offset`, with `next_offset`, as lists.

**Access.** The parent record must be readable (`404` otherwise, on every
door). A section is withheld from a caller who can never read its entity or
may not read a field its `via`, `where` or `sort` names: absent from
answers, `404` by name, removed from the served contract. Rows and fields
are those the list gives the caller. A timeline is decided per source (its
`at`, `title`, `text` and `direction` too): a source the caller may not see
is left out of the timeline and of its served definition, the others still
show, and a timeline with none left is withheld.

**Surfaces.** `GET /api/v1/records/{entity}/{id}/related` (first page of
every visible section, no arguments), `GET
/api/v1/records/{entity}/{id}/related/{section}?limit=&offset=` or
`?limit=&cursor=` for a timeline (other arguments are 400; `offset` on a
timeline and `cursor` on a list too), MCP `related {entity, id, section?,
limit?, offset?, cursor?}`, and `related` in `/api/v1/meta` with `title`,
`kind`, `limit` and `sort` filled in. A timeline answers `sources`, `items:
[{entity, id, at, title?, text?, direction?}]`, `total` and `left_out` (first
page only) and `next_cursor`. Change review lists sections added, changed and removed and,
per role, whether it sees each added or changed one, or a timeline without
some sources.

#### 4.12.1a Starting a record from another (`create_from`)

`create_from:` on an entity declares buttons that start a new record of another
entity from one of its records, with values worked out from it, and optionally
one line of the new record (an entity with a `part_of` link to it). Nothing is
written by the button: it answers the filled-in values and a batch that saves
them, which the caller may change and sends to `POST /api/v1/batch` as
themselves, through every ordinary check (access, field write policy,
invariants, locks). It saves typing; it grants nothing.

| Key | Meaning |
|---|---|
| `title` | button label (default: its name, `[a-z][a-z0-9_]*`) |
| `when` | expression on the record; the button applies only when exactly true |
| `create` | entity of the new record (required) |
| `fill` | `{field: expression}` on the record; stored fields only, not the lifecycle field or a numbered field |
| `line.entity` | entity of the one line; it must have exactly one `part_of: true` link to `create`, which is set to the new record by itself |
| `line.fill` | `{field: expression}` on the record, as `fill` |
| `line.copy` | `{line field: field of the new record}`: the value the new record is saved with (`$new.<field>` in the batch) |

**Access.** The record must be readable by the caller (else 404). A button is
withheld (absent from `/api/v1/meta` and the answers, 404 by name) unless the
caller may ever create the new record and its line, may write every field the
button gives, and may read every value its `when` and `fill` expressions read
(`lookup_hidden` on each path). Expressions bind the record with its computed
values and `user`.

**Surfaces.** `GET /api/v1/records/{entity}/{id}/create_from` (every usable
button whose `when` holds, each worked out), `GET
/api/v1/records/{entity}/{id}/create_from/{name}` (one; 409 `not_available`
when `when` does not hold), MCP `start_from {entity, id, name?}`. Each answer:
`{name, title, from: {entity, id}, entity, values, line?: {entity, link,
values, copy}, batch: {operations}}`; the first operation creates the record
(`ref: new`), the second the line. The built-in screen shows the buttons on the
record's page and opens the new record's form filled in, saving the batch.
Change review lists buttons added, changed and removed and, per role, whether
it gets each added or changed one.

#### 4.12.2 Merge

`merge:` on an entity lets a person with one of its `roles` merge a duplicate
record (`drop`) into another (`keep`). Keys: `roles` (required, contract
roles), `refuse: [{when, message}]`, `collapse: [{entity, via, key}]`,
`keep: {set}`, `drop: delete | {set}` (required). Expressions bind `keep`,
`drop` (worked-out records) and `user`; lookups (`find`, `count`,
`unique_code`) are rejected at validation, as are `set` on `file` fields,
`delete` on a connector entity, and a `collapse` entity without its own
`merge`, a `via` that is not a ref to this entity, or a `key` that is not a
field or stored computed value.

The plan (computed for the preview and again inside the confirming
transaction): refusal checks (`refuse` only on the top-level merge), then
collapsed children (matched by `key`, merged first by their own section),
then `moves`: every `ref` field of every entity pointing at `drop`, ids
ordered by `created_at, id`; then `fill`: the kept record's empty fields
from `drop`, except the lifecycle field, `unique`, numbered, `from` and
`user` fields, links mapped through the collapse; then `keep.set` and the
drop action. The merge writer changes links in records locked by
`lock_states` or a final stage (the link only, audited) and recomputes
stored computed values of every record it writes; it refuses (`409
merge_busy`) while a linked record of a sending entity is in a locked stage,
and (`409 record_locked`) when `drop` is locked, or `keep` is locked and
would be filled or set. File fields filled from `drop` are re-owned. After
writing, affected parents' kept rollups are recounted and deleted parents'
kept values are removed. Floors apply to the final totals. Both preview and
confirmation refuse a broken floor with `422 invariant_failed` and the
rollup's message. Changed records' invariants and `unique` fields are then
checked on confirmation. A failed check rolls the entire merge back.

Surface: `POST /api/v1/records/{Entity}/{keep}/merge {drop}` previews (read
of both records, update on both, and one of the merge `roles` or an
all-data person not using a key) and returns a `confirm_token` (10 minutes, single use,
stored as its SHA-256 in `_merge_tokens`, bound to the actor, the key,
entity, both ids and the plan's digest). `{drop, confirm_token}` confirms:
spent first, the plan recomputed, `409 stale_preview` when its digest
differs; keys get `403 person_required`. Each merge is logged in `_merges
(id, entity, keep_id, drop_id, at, actor, surface, plan)`. Not on hosts
without transactions (`501 merge_not_supported`). Meta: `can.merge`.
Contract cases: `when: {merge: {entity, id, drop, as?}}`.

The preview and result use read access before the merge, count unreadable moves
as `hidden` per link, and count omitted collapses in `hidden_collapses` by child
entity if either record is unreadable. They omit matching `value`s when the key
or a field it uses is hidden and use `null` for hidden labels.
Hidden link fields leave `field` out of moves, count every id as `hidden`, and put omitted collapses in `hidden_collapses`.

### 4.13 Tests

```yaml
tests:
  - id: weighted_value_basic
    target: computed:Deal.weighted_value
    given: { amount: 100000, probability: 30 }
    expect: { weighted_value: 30000 }
  - id: discount_owner_approval
    target: decision:discount_approval
    given: { discount: 20, tier: silver }
    expect: { approval: owner }
  - id: cannot_win_without_amount
    target: command:close_deal
    given: { record: { stage: proposal, amount: 0 }, input: { final_amount: 0 } }
    expect_error: invariant:won_needs_amount
  - id: sales_cannot_see_cost
    target: policy
    given: { principal: { role: sales }, action: read_field, resource: Deal.cost }
    expect: deny
```

Every computed field, decision, command with effects and policy rule SHOULD have at least one test; Build mode MUST generate tests for every element it adds or changes. Tests run in-memory against the bundle (SQLite in-memory for command tests).

### 4.14 Layers and merge

**Stable element keys.** Every element has a stable key independent of file layout: `entity:Deal`, `entity:Deal.field:amount`, `entity:Deal.computed:weighted_value`, `command:close_deal`, `decision:discount_approval`, `policy:sales_own_deals`, `view:pipeline_by_stage`, `ui:Deal.grid`, `automation:stale_big_deal_followup`, `test:weighted_value_basic`. Keys are what layers, diffs, traces and audit refer to.

**Merge annotations.** The published JSON Schema marks every property with `x-keelson-merge`:

| Annotation | Meaning | Examples |
|---|---|---|
| `override` | later layer replaces value | `description`, `label`, `default`, `max`, UI sections, decision table content, guard expression |
| `append` | later layer adds items | `fields`, `computed`, `invariants`, `lifecycle.states` (non-terminal, inserted before terminal), `effects` of extension-owned commands, `policies`, `views` |
| `forbid` | later layer may not change | field `type`, `ref` target, `lifecycle.field`, `command.on`, element keys |

Later layers MAY `hide: true` an inherited field/command (removes from UI and generated surfaces for that deployment via policy) but MUST NOT delete it.

**Merge algorithm.** Layers are merged in declared order by element key using the annotations. Each element in the effective contract records `origin` (layer that created it) and `overridden_by` (layers that changed it).

**Change requests target one layer.** A CR's diff is a JSON Patch against **one layer's source** (normally the deployment's top extension layer), never against the effective contract. The validator merges and checks the result.

**Template upgrade = 3-way merge** of (old base, new base, extension layer). Output is a CR on the extension layer that:
- applies base-layer `was:` renames to references in the extension layer automatically;
- reports conflicts where the extension overrides a property the new base also changed, or references an element the new base removed (conflict must be resolved before the CR can validate).

**Namespacing.** Extension-created entities/fields SHOULD use the deployment namespace prefix (`acme_`) only when a collision with a base element exists; the validator reports collisions at upgrade time.

### 4.15 Versioning and format evolution

- **Version identity = content hash** (`sha256` of the normalised effective contract). Each environment also keeps a local sequence number (`seq`) for display only. Webhooks, events, audit and traces carry the **hash** (`keelsoncontracthash`), plus `seq` for convenience.
- Templates use semver (`template:crm@3.2.0`).
- **Contract format** uses semver: `format: keelson/1.0`. A minor version only adds optional properties/sections; a major version may change meaning. The engine rejects contracts with a higher minor than it supports, supports all minors of its major and the previous major, and ships `keelson upgrade-format`.
- Properties prefixed `x-` are ignored by the engine (tooling metadata).
- Reserved now for future minors: `functions:` section and the `fn.<namespace>.<name>()` CEL namespace (WASM functions), `tenancy:` section.
- **Capability requirements:** `keelson.yaml` declares what the contract needs beyond core, e.g. `requires: [fieldtype:ic_number@1, storage:postgres]`. The engine refuses to load a contract whose requirements its build doesn't satisfy, with a clear error.

## 5. Expression language

### 5.1 Base

CEL (Common Expression Language) via the `cel` crate. Chosen because it is non-Turing-complete, side-effect free, bounded and widely known.

What Keelson builds on top (the crate does not provide these):
- **Type-checker** over the CEL AST using contract field types: catches unknown fields, wrong types, mixed currencies, non-translatable filters at compile time. This is a significant work item (weeks), scheduled in M1.
- **Decimal type** as a custom `Val` with arithmetic for both operand orders (`100 * amount` and `amount * 100`); integer literals are promoted to decimal when the other operand is decimal (done by the type-checker rewriting the AST).
- **Tracing** by walking the AST and evaluating node by node (explain mode only; normal evaluation uses the fast path).
- **String escapes**: in a quoted string `\n` is a line break, `\t` a tab, and `\'`, `\"`, `\\` the character itself; any other backslash is kept as written, so a `matches()` pattern such as `'\bsdn\b'` arrives whole.

### 5.2 Bindings

| Name | Available in |
|---|---|
| fields of the current record (bare names), `self` | computed, invariants, guards, preconditions, effects |
| `input` | commands |
| `user.name`, `user.roles`, `user.via` | move guards and access conditions |
| `principal` (`user_id`, `roles`, `team_ids`, `managed_team_member_ids`) | everywhere except stored computed |
| `now`, `today` | everywhere except stored computed; fixed once per request |
| `event`, `item` | automations |
| ref traversal `company.tier` | one hop in v1 (planner preloads) |

### 5.3 Function library v1

`date(x)`, `days_between(a,b)`, `days_since(x)`, `add_days(d,n)`, `round(x,n)`, `min`, `max`, `abs`, `coalesce`, `contains`, `starts_with`, `lower`, `upper`, `len`, `money(amount,'MYR')`, `decide(name, map)`, `count()/sum()/avg()/min()/max()` (views only), `start_of_month(d)`, `end_of_month(d)`, `start_of_week(d)`. Cross-record values such as `last_activity_at` are **rollups** (§4.5.1), not expressions.

Implemented so far (see skills/keelson/SKILL.md, "Expressions"): `if(c,a,b)` (lazy), `today()`, `now()`, `days_between(a,b)`, `hours_between(a,b)`, `add_days(d,n)`, `add_hours(dt,n)` and `date(value, format)`, which formats rather than converts. `today()` uses `app.timezone`, a fixed UTC offset; time zone names are not supported yet. Text: `domain(address)` (the domain of a mail address, lower-cased, `''` for anything that is not one; `Name <a@b.com>` is read as `a@b.com`) and `addresses(text)` (the addresses in a list written with commas or semicolons, lower-cased, each once, others dropped). `is_email(x)` (one plain address). `labelled(text, label, labels)`: in text where each label is on a line of its own and its value on the next (an empty value has no line), the next non-empty line after the first line equal to `label` (ignoring case and surrounding spaces), null when that line is one of `labels` (the form's labels: the value was empty), the text ends, or the label is absent. In automations only: `find(Entity, field, value)`, `find(...).field`, `count(Entity, field, value)` and `unique_code(name, Entity.field, max)` (§4.11).

Money arithmetic uses decimal semantics; mixing currencies is a type error.

### 5.4 SQL-translatable subset

For `where` in views, policies' row filters, filterable computed fields and DB `CHECK` constraints, only: field refs (incl. one-hop refs → JOIN), literals, `principal.*`, `now/today`, comparison, `&& || !`, `in`, `contains` (lists), `starts_with`, `== null`, arithmetic on numerics/dates. The compiler translates to `sea-query` expressions and rejects anything outside the subset with a clear error. **[VERIFY]** exact type mapping of CEL null/decimal semantics to SQL three-valued logic; spike required.

### 5.5 Limits

Max expression length 4 KB; nesting (brackets, lists, calls, `!` and `-`) at most 32 levels deep, so a deeply nested formula is refused instead of overflowing the stack; evaluation cost budget per expression; no recursion (CEL has none). `decide()` depth 1 (decisions cannot call decisions in v1).

## 6. Runtime semantics

### 6.1 Command execution pipeline

```
1  resolve principal + scopes                  (auth)
2  load bundle (pin version)                    (ArcSwap)
3  authorise action (role/scope/command)        (policy)       → 403 + trace
4  validate input against command schema                        → 422
5  BEGIN transaction (Postgres: READ COMMITTED + row locks; SQLite: BEGIN IMMEDIATE)
6  load target record(s) FOR UPDATE and rows read by guards/preconditions (refs) FOR SHARE;
   check row filter (record-level policy) → 404 (not 403, no existence leak)
7  check row_version if If-Match supplied                        → 412
8  evaluate precondition / lifecycle guard                       → 409 + trace
9  evaluate require_approval → if needed: persist pending op, emit ApprovalRequested, COMMIT, return 202
10 apply effects in order (call → nested, depth ≤ 3)
11 recompute stored computed fields of touched records
12 check invariants on touched records                          → 422 + trace, ROLLBACK
13 enforce field-level write policy on fields whose new value derives from `input`
   (generated CRUD: all changed fields)                          → 403
14 write audit entries + outbox events (same tx)
15 COMMIT; record idempotency key result
16 return result (field masks applied)
```

- **Field write policy vs effects:** a contract-defined effect that sets a field from a non-input expression (e.g. `stage: 'won'`, `close_date: today`) runs with the **command's authority**: if the principal may run the command, those effects apply even to fields they can't edit directly. Field write policy applies to values that come from `input` and to generated `update_*`. The compiler lists, per command, which restricted fields it can change, shown in `check_policy`.
- **Isolation:** default Postgres READ COMMITTED with the locks above. Commands with cross-record invariants or aggregates SHOULD declare `isolation: serializable`; the kernel then runs SERIALIZABLE and retries on serialization failure (SQLSTATE 40001) up to 3 times with jitter. SQLite uses `BEGIN IMMEDIATE` (single writer).

### 6.2 Reads

The read planner builds SQL from: entity + requested fields + view/filters + row filter (policy) + pagination. One-hop `ref` values used by computed fields are **batch-loaded** per page (one query per ref entity, not per row) to avoid N+1. Virtual computed fields are evaluated in Rust after fetch unless translatable and needed for filter/sort. Field masks remove fields the principal cannot read (never sent, not nulled-with-a-hint).

### 6.3 Concurrency and idempotency

- Optimistic concurrency via `row_version` + `If-Match`/`expected_version`. Without it, last-writer-wins at field level within a command's lock.
- `Idempotency-Key` header (REST) / `idempotency_key` argument (MCP) REQUIRED for commands marked `idempotent: true`; results kept 24 h.

### 6.4 Events and outbox

- Outbox table `keelson_outbox(id, type, type_version, payload, contract_hash, causation_id, causation_depth, created_at, lease_owner, lease_until, dispatched_at, attempts, next_attempt_at)`.
- **Lease-based claiming:** a short transaction claims rows (`UPDATE … SET lease_owner, lease_until WHERE id IN (SELECT … FOR UPDATE SKIP LOCKED LIMIT n)`) and commits; delivery happens outside any DB transaction; a second short transaction marks `dispatched_at` or schedules a retry. Expired leases are reclaimable. No transaction is held open across HTTP calls.
- Delivery is **at-least-once**; consumers dedupe by event `id`. **Per-record ordering is not guaranteed**; consumers needing order use `row_version` in the payload.
- **Automations are idempotent by construction:** a write that fires an automation inserts its run into `_automation_runs` as the last statement of the write's own transaction (on the Cloudflare Worker, where nothing rolls back, the write is synchronous and a refusal earlier in it never leaves a run behind). The run's unique key is `(automation, entity, id, record version after the write)`, inserted with `ON CONFLICT DO NOTHING`: a retried request queues nothing twice, while a deal won twice fires twice. A batch fires from its final state, once per automation and record.
- Consumers: automations, webhooks, internal audit projections, MCP resource notifications (later).

### 6.5 Automation runner

- **The queue** `_automation_runs`: automation, entity, record id, trigger, key, `due_at`, `step` (actions completed), attempts, status (`queued`, `done`, `failed`, `cancelled`, `skipped`), error and error count, contract version, `fired_by` (who made the change), chain depth and root event. A pause switch per automation lives outside the contract (`_automation_settings`): while paused nothing is queued for it and its queued runs wait.
- **A run** looks its automation up in the live contract: removed, renamed or now watching another entity → `cancelled`; its record gone → `skipped`. Each action is made by the actor `automation:<name>`; the audit row carries that actor and `automation run <run id>` as the surface. The action and the run's `step` are written in one transaction, moved on only from the value this runner read, so a run that stops continues after its last completed action and two runners never both make one.
- **Definition changes**: a run records a fingerprint of its automation (title aside). One that has made an action continues only that definition: changed since → `cancelled`, and "Run again" is refused. A `move:` action makes exactly the named move or fails (the record must be in one of its `from` states, and a write to its `to` state must make that move). A chained run's `fired_by` is the person whose change started the chain.
- **Retries**: only server and database errors (5xx, `db_error`) retry, after 1 minute, 10 minutes and 1 hour. A rule refusal fails at once; failing again with the same error (after "Run again") increments the row's error count.
- **Loops**: a run's writes fire further automations in the same chain (root event), up to depth 5 (a deeper one is recorded as `failed`) and at most 100 writes per root event; an automation never fires again on the same record within its chain.
- **Hosts**: native, a runner thread with its own connection, woken every 30 s and by each request that queued a run, taking the same write lock as requests (Postgres leases with `FOR UPDATE SKIP LOCKED` later); `keelson dev` and stdio MCP run queued work right after the request; Cloudflare Worker, a Durable Object alarm set to the earliest `due_at`, running a slice (about 200 ms or 100 runs) and setting itself again. All hosts call `automations::run_due`.
- **Admin**: `GET /api/v1/automations`, `GET /api/v1/automations/runs?status=` (build scope; error text to admins only), `POST /api/v1/automations/runs/{id}/retry`, `PUT /api/v1/automations/{name}/paused` and `POST /api/v1/automations/{name}/existing` (owner), and the same as MCP tools.
- **Date rows**: a date trigger is a future queue row, keyed `(automation, record, date value)`, armed when the record is created or its date changes (the row for the old date is replaced; no date, no row) and deleted with the record. `_automation_settings` keeps, per date automation or schedule, a fingerprint of the definition and `armed_from`: on every contract load (`clock::sync`) one that is new or changed is armed from that moment, so nothing fires for history, and a backfill pass pages through existing records by id (300 a tick, no long transaction) arming those still to come.
- **Schedules**: `last_slot` per automation. When the latest slot (in `app.timezone`, a fixed offset) is newer, one pass over `for` (paged by id, 300 a tick, a cursor kept between ticks) queues a run per matching record keyed `(automation, slot, record)`. After downtime or a pause it catches up once, with the latest slot; a new or changed schedule starts at its next slot. Date and schedule runs start their own chain, `fired_by: clock`.
- **Re-arming**: the arming fingerprint is the definition plus `app.timezone`, so a changed zone recomputes due times; an automation that leaves the contract forgets its arming, so a rollback or re-add arms again from then, with a backfill. Queue rows are indexed by `(entity, record_id, automation)` so arming and deleting a record's rows stay cheap however long the queue.
- **Bursts**: runs the clock fires (dates, slots) start at most 100 a minute per automation; the rest wait a minute. A paused date automation's rows each run once on resume, `if` checked then. The clock's own work (backfill, slot passes) counts inside the runner's slice budget.
- **Waking**: `next_due` is the earliest queued run, the next slot of each schedule that is not paused, or now while a pass is under way; the Worker's alarm is set to it, the native runner thread checks every 30 s, `keelson dev` every 30 s when idle.

### 6.5.1 Housekeeping

Retention jobs prune `keelson_outbox` (dispatched > 7 days), `keelson_idempotency` (> 24 h), `keelson_jobs` (completed > 30 days), expired preview environments, and soft-deleted records past `retention.soft_deleted`. All configurable.

### 6.5.2 Sending after a sign-in recovers

The native SQLite worker refreshes the saved sign-in of each send-only Microsoft 365 connector
at startup and hourly. It checks again in five minutes after a temporary error. A refusal sets
`reconnect_needed` and gives REST and MCP connector status a readable `reason`. The same alert
and recovery ids cover refusals found by health checks and final send failures. An immediate
refresh diagnoses the failure. A successful immediate refresh leaves the flag set for the next
scheduled check or a new sign-in.

Saving a new sign-in or clearing the flag through the scheduled check sets the private
`resend_pending` mark. The worker consumes it when the send-only connector has a usable
sign-in and the database work succeeds. For each record it requires the latest attempt to
match the connector, to have failed within seven days with the sender's sign-in error and
code blank or `401`, and to have had its result applied without error. At most three such
failures may exist for the record in that period. The record must be in the failed result
state at the attempt's record version plus one. Valid current recipients must match the
logged lists before or after a reply's fallback To is filled. The From mailbox, sender name,
subject, message text and signature must match the values prepared for the failed attempt.
Emails that failed before this upgrade stay Failed for a person to review and resend.
Kept documents must have been rendered by approval, and the answered thread must have no
outgoing mail later than approval.
The first attempt's creation time for that record version is used for these comparisons.
The send move must include the configured Failed state in its `from` list.
The mailbox must still be in the configured list and the connector's choices, the owner must
still have an account and be able to read the attachment and reply references, and current
computed values and links must satisfy the invariants. The owner must still be able to update
the email, hold any role required by the send move and pass its current guard as a screen user.

The worker compares and increments the version, writes the sending state under the connector
actor, updates stored rollups, fires the send move's automations and inserts a fresh attempt
with the original owner in one database transaction. The original approval fields and any
records created by the approval are preserved. Each owner gets one
notice per run, naming up to ten readable records and counting the rest. The AI agent can
read connector status and the send log with build scope. The recovery mark and engine move
have no public entry point. Other failures stay in the failed result state.

### 6.6 Errors

All surfaces map kernel errors to one model:

| Kernel error | REST | MCP | Notes |
|---|---|---|---|
| `Unauthenticated` | 401 | auth error | |
| `Forbidden{trace}` | 403 | tool error `isError: true` | trace redacted to what principal may see |
| `NotFound` | 404 | tool error | also used for row-filter misses |
| `Validation{field_errors}` | 422 | tool error with field errors | |
| `Conflict{guard|precondition, trace}` | 409 | tool error | |
| `VersionMismatch` | 412 | tool error | |
| `ApprovalPending{op_id}` | 202 | success with status `pending_approval` | |
| `RateLimited` | 429 | tool error | |

REST error body: RFC 9457 `application/problem+json` with `code`, `trace_id`, optional `explain_url`.

## 7. Storage

### 7.1 Logical → physical

The compiler maps the effective contract + storage profile to physical DDL. Table name = `snake_case(entity)`; column = field name. Physical names are recorded in `keelson_schema_map` so later renames don't depend on guessing.

### 7.2 Engine-owned tables

`keelson_contract_versions`, `keelson_environments`, `keelson_change_requests`, `keelson_migrations`, `keelson_outbox`, `keelson_jobs`, `keelson_pending_ops`, `keelson_idempotency`, `keelson_audit`, `keelson_principals`, `keelson_api_keys`, `keelson_mcp_clients`, `keelson_schema_map`, `keelson_files`, `keelson_user_views`, `keelson_instances` (v1.1).

### 7.3 Storage adapter trait (sketch)

```rust
#[async_trait]
pub trait StorageAdapter: Send + Sync {
    fn capabilities(&self) -> StorageCaps; // transactional_ddl, concurrent_index, rls, branching, listen_notify, skip_locked
    async fn begin(&self, mode: TxMode) -> Result<Box<dyn Tx>>;
    async fn apply_migration(&self, step: &MigrationStep) -> Result<()>;
    async fn branch(&self, from: &EnvRef, opts: BranchOpts) -> Result<EnvRef>; // may return Unsupported
    async fn subscribe(&self, channel: &str) -> Result<BoxStream<'static, Notification>>;
    fn dialect(&self) -> Dialect;          // sea-query backend selection
}
```

Capabilities drive behaviour: e.g. without `listen_notify`, the engine polls; without `branching`, dry run uses a scratch database (§11.4).

### 7.4 Storage profile

```yaml
storage:
  provider: postgres                 # postgres | sqlite
  connection: ${secret:DB_URL}
  region: my-kul                     # checked against the provider's reported region at startup where the provider exposes it; mismatch = refuse to start
  tenancy: single                    # v1: single. Later: shared_schema | schema_per_tenant | db_per_tenant
  computed_default: virtual
  encryption:
    pii_fields: none                 # v1: none (rely on provider at-rest encryption). v1.1: column (AES-GCM + blind index)
  files: { provider: s3, bucket: crm-files, region: ap-southeast-5, endpoint: null }
  backups: { pitr_days: 7 }          # informational; delegated to provider
  retention: { audit: 7y, soft_deleted: 30d }
  pool: { max: 20 }
  naming: snake_case
```

**Tenancy [DECISION]:** v1 is **single-tenant: one deployment = one storage binding = one effective contract**. An agency serving many clients runs one deployment per client (cheap with SQLite or a small Postgres). Different clients can therefore have different extension layers without any tenancy logic. Multi-tenancy is designed in but not built: a `TenantResolver` trait (request → tenant) and a reserved `tenancy:` contract section; `tenant_id` columns, RLS and per-tenant audit chains arrive with it.

Column-level PII encryption with a blind index for exact-match lookup is deferred to v1.1.

### 7.5 Migrations

- Generated from the diff of effective contracts (old → new) + storage profile, as an ordered list of **steps**, each tagged with phase: `expand`, `backfill`, `contract`.
- Approved migrations are stored immutably in `keelson_migrations` (id, cr_id, steps, checksum, applied_at per phase). Approved files are never regenerated.
- DDL safety rules (Postgres):
  - Indexes: `CREATE INDEX CONCURRENTLY` (outside transaction).
  - New NOT NULL: add nullable → backfill → `ADD CONSTRAINT … CHECK (col IS NOT NULL) NOT VALID` → `VALIDATE CONSTRAINT` → `SET NOT NULL` (uses the validated check, PG12+) → drop helper check.
  - New FK: `NOT VALID` then `VALIDATE`.
  - Type change: never in place; new column + backfill + switch + drop (breaking class).
  - `lock_timeout` set on every DDL step; failure retries with backoff, then marks the step failed.
  - A failed `CREATE INDEX CONCURRENTLY` leaves an INVALID index (a unique one still enforces uniqueness). Before retry and on startup the runner detects invalid indexes it created (`pg_index.indisvalid = false`) and removes them with `DROP INDEX CONCURRENTLY`.
  - New columns with **volatile defaults** (e.g. generated UUIDs, `now()`) rewrite the table; the planner adds them nullable + backfill instead and flags table size in impact.
  - On Postgres 18+, `ADD … NOT NULL NOT VALID` can replace the helper CHECK step; the planner picks by server version.
- SQLite: supports `ADD COLUMN`, `RENAME COLUMN` (3.25+), `DROP COLUMN` (3.35+); other changes use the documented table-rebuild procedure. `PRAGMA foreign_keys=OFF` must be set on the connection **before** `BEGIN` (it is a no-op inside a transaction), then `PRAGMA foreign_key_check` before commit and re-enable after. Acceptable because SQLite targets local/small data.

## 8. Identity and access

### 8.1 Principals

| Kind | Example | Auth |
|---|---|---|
| `user` | Ali (sales) | local: owner token; cloud: OIDC JWT from IdP |
| `service` | Zapier integration | API key (hashed with argon2, prefix-identifiable) |
| `ai_client` | Claude Desktop via MCP | OAuth 2.1 access token; carries `acting_for` user |
| `system` | `system:automation`, `system:migration` | internal only |

### 8.2 Authentication

- **Sign-in gate in front** (Cloudflare Access or another identity-aware proxy): never trusted for identity. The server only notes, in memory, when a signed-in request through the tunnel last carried the gate's header (`Cf-Access-Jwt-Assertion`, presence only, value never kept) and when a request to `/mcp`, `/oauth/token` or `/oauth/register` last came through without it; admins read it as `gate` in `GET /api/v1/remote-access` and MCP `remote_access_status` (docs/remote-access.md).
- **Local profile:** single owner principal; token printed on first run; stdio MCP is trusted as the local owner (process-level trust).
- **Cloud profile:** engine is an OAuth 2.1 **resource server**. Tokens are issued by an external IdP (Keycloak, Zitadel, Entra ID, Google, Auth0, Supabase Auth). Engine validates JWT (issuer, audience, expiry, JWKS rotation) and maps claims to principals.
- **MCP over HTTP:** follows the MCP authorization spec: serves Protected Resource Metadata (RFC 9728) pointing at the IdP; clients use resource indicators (RFC 8707) so tokens are audience-bound to this server. `rmcp` auth support is client-side only, so Keelson builds the resource-server pieces as axum/tower middleware: the RFC 9728 metadata endpoint, JWT validation with audience check, and `WWW-Authenticate` challenges. **[VERIFY]** which IdPs support Client ID Metadata Documents (preferred; Dynamic Client Registration is deprecated in MCP) as needed by Claude and ChatGPT connectors; publish a tested matrix.

### 8.3 Policy model (contract)

```yaml
roles:
  owner:   { description: Full access }
  manager: { inherits: [sales] }
  sales:   {}
  viewer:  {}

policies:
  - id: sales_own_deals
    role: sales
    allow: [read, create, update, command:close_deal, command:lose_deal]
    on: Deal
    where: "owner == principal.user_id"
  - id: manager_team_deals
    role: manager
    allow: [read, update, command:*]
    on: Deal
    where: "owner in principal.managed_team_member_ids"
  - id: hide_cost
    on: Deal
    fields: { cost: { read: [manager, owner], write: [owner] } }
  - id: build_access
    role: owner
    allow: [build:propose, build:approve]
```

Semantics: **default deny**. A principal may perform an action on a record if any policy for one of its roles allows the action **and** the record matches that policy's `where`. Field rules restrict read/write per field by role (v1: role-based only, not record-dependent).

- **Links that must agree.** For access checks through links, an entity
  invariant whose whole expression is `A == B` (either order), where each
  side is 1 to 3 `ref` links ending on the same entity type, declares two
  ways to reach the same record (for example `customer == deal.customer`).
  The invariant is enforced on every save. Access leak checks compare both
  ways as the same record, using the shorter path (lexical order breaks
  ties); runtime access evaluation is unchanged. An optional link is written
  `quotation == null || customer == quotation.customer` (the null test names
  the link the longer way starts with).

### 8.4 Enforcement design

| Check | Mechanism |
|---|---|
| Can this principal perform action X on entity type E? | Compiled action table: `(role, entity, action) → [policy ids]`, after role inheritance |
| Which rows can be listed? | `where` filters compiled to SQL predicates (§5.4), OR-ed across allowing policies, AND-ed with request filters |
| Can this principal act on this specific record? | Same `where` evaluated in Rust on the loaded record (and enforced in the SELECT … FOR UPDATE) |
| Which fields are visible/writable? | Field mask computed at bundle compile time per role set, cached |
| Defence in depth | Postgres RLS optional (multi-tenant later); not required in single-tenant v1 |

**Policy analysis by enumeration.** Because v1 policies are role-based for actions and fields, questions like "can any `sales` principal read `Deal.cost`?" or "who gains access in this CR?" are answered exactly by enumerating roles × entities × actions × fields over the compiled tables. Row filters are reported as conditions ("only where owner == principal.user_id"). Exposed as the `check_policy` Build tool and in CR impact (policy diff).

**[DECISION] Cedar deferred.** Cedar was considered for authorisation and static analysis. It doesn't produce SQL row filters (partial evaluation is experimental), and v1's role-based model is fully analysable by enumeration, so Cedar would add a second policy language without v1 benefit. Revisit when record-dependent field rules or ABAC arrive (v1.1+); the contract policy format is designed so it can compile to Cedar later.

**Approvals** are not policies: approval gates live in command effects (`require_approval`, §4.9.1); the approver role is resolved and checked against defined roles at compile time.

### 8.5 Users and teams directory

The engine provides system entities, readable in the contract and extendable by layers (append fields only):

```yaml
entity: User      # system, origin: core
fields: { email, display_name, roles: list(text), teams: list(ref(Team)), active: bool, external_id }
entity: Team      # system
fields: { name, manager: ref(User), members (inverse of User.teams) }
```

- `principal.user_id`, `principal.roles`, `principal.team_ids` (teams the user belongs to) and `principal.managed_team_member_ids` (members of teams the user manages) are derived from these records at request time (cached per request).
- **Claim mapping** (cloud profile settings): map IdP claims to `User` on first login (just-in-time provisioning) and roles/teams from groups claims, e.g. `roles_from: groups`, `map: { "crm-managers": manager }`. Unmapped users get no roles (default deny).
- Local profile: one `owner` user created at init.

### 8.6 Scopes

Scopes cap what a token can do regardless of the user's roles:

| Scope | Grants |
|---|---|
| `use:read` | reads, views, explain |
| `use:write` | + commands (including generated CRUD) |
| `build:propose` | + Build tools: explain_contract, propose, simulate, preview, validate |
| `build:approve` | + approve/reject CRs (still requires `build:approve` policy on the user) |
| `admin` | settings, keys, MCP clients |

Effective permission = user policies ∩ token scopes ∩ client allowlist.

### 8.7 MCP client controls

Per registered MCP client: allowed scopes, tool allowlist/denylist, rate limit, read-only toggle, environment binding (e.g. production read-only for developer agents). Unknown clients get `use:read` only until an admin approves.

## 9. Surfaces

All surfaces are generated from the active bundle and rebuilt on swap.

### 9.1 REST

Base: `/api/v1`. One deployment serves one environment (environment is bound by the server profile, not the URL); preview environments run on their own sub-host or port. Contract-derived routes:

| Route | Purpose |
|---|---|
| `GET /entities/{entity}` | list (filter, sort, cursor pagination, fields) |
| `GET /entities/{entity}/{id}` | get |
| `POST /entities/{entity}` | `create_<entity>` |
| `PATCH /entities/{entity}/{id}` | `update_<entity>` (If-Match) |
| `DELETE /entities/{entity}/{id}` | `delete_<entity>` |
| `POST /commands/{command}` | run command (`target_id`, `input`, Idempotency-Key) |
| `GET /views/{view}` | run view (params) |
| `GET /explain/value/{entity}/{id}/{field}` | trace for a computed value |
| `POST /explain/access` | why allowed/denied |
| `POST /uploads`, `PUT`/`POST /uploads/{token}` | one-time upload link: `{name, mime?}` → `{url, expires_at, name, max_mb, how}`; the raw bytes sent to `url` (no sign-in, one file, 10 minutes, token kept as SHA-256) become a pending file of the asker, as `POST /files`; `not_found`, `link_used` (409), `link_expired` (410), `empty_file`, `too_large`, `too_many_links` (429, 20 unused) |
| `GET /files` | the Files page: every live attachment and kept document version the caller may read (`q`, `type`, `kind`, `entity`, `sort`, `limit` ≤ 200, `offset`; answers `items`, `total`, `next_offset`, `types`, `kinds`; any other parameter is 400 `bad_request`) |
| `GET /meta/contract` | effective contract (filtered by principal) |
| `GET /meta/ui` | UI metadata for renderer |
| `GET /openapi.json` | OpenAPI 3.1, regenerated per version |
| `/changes/*` | Change requests (build scope to read or propose, owner to decide). `GET /changes` returns `{items, total, limit, offset, next_offset?}` with proposed changes first, each group newest first with id as the tie-breaker. `limit` defaults to 25 (1–200), `offset` to 0. Light items include the applied version, change class and test counts when known. `report=1` includes full reports with viewer redaction. `GET /changes/{id}` includes the report, proposed contract and test cases. Use `contract=0` to read just the change and its report. |
| `/approvals/*` | pending operations + CR approvals |

Filtering syntax: `?filter=` with the SQL-translatable CEL subset (validated, parameterised; never string-concatenated). Pagination: opaque cursor on `(sort keys, id)`. Response header `Keelson-Contract-Hash`.

Documents are served with `Cache-Control: no-transform`, which tells proxies such as Cloudflare to skip rewrites such as email obfuscation and minification.
Barcode and QR rectangles in layout blocks and table cells count toward the
1,000,000 drawing-command limit. Excess barcode work is refused before layout
in both PDF and HTML with `422 render_failed` and the "too large to draw" message.

#### Current and kept documents

With no kept version, an unversioned request draws the current record as
a draft. With a kept version, a non-terminal state reachable from the
initial state without taking the `freeze_on` move normally shows a draft.
If the state is also reachable from where that move ends without going
through the initial state or any state where the move starts, it shows
the latest kept version. All other states with a kept version show that
version too. `?version=N` opens a specific kept version and `?preview=1`
requests a draft. HTML, PDF, JSON and the corresponding MCP tools share
this rule. Opening the selected kept version requires permission and
otherwise returns `403 not_allowed`.

The record document list includes `draft_current: true` when kept
versions exist and an unversioned request opens a draft. The Files list
shows each kept version the caller may open, with an explicit version URL.
Email attachments mapped with `to: attach_document` select the newest
kept document for the linked record and prefer its PDF. This also applies
while the record's unversioned document is a draft.

A document can opt in to a record expression with `documents.<name>.when`.
It sees fresh values, including rollups, and sees the resulting record
when evaluated during `freeze_on`. An absent condition offers the
document as usual. An expression uses the layout truth rules and an
evaluation error counts as false. The contract rejects a customer or
supplier condition that depends on a field its audience cannot see.
Before evaluation, the engine checks every dependency against the
actor's access, including linked and computed values and paths in
branches that could be skipped. A hidden dependency has the same
visible effect as false and refuses the issue move with 403 regardless
of its value. A readable false condition skips drawing and keeping the
document on that move.

When a document does not apply, the record list omits it unless it has
kept versions, in which case it sets `preview_available: false`.
Unversioned requests then open the latest kept version when there is one.
Explicit draft and template previews return 404. REST formats and MCP
share the same behavior. Kept versions, including those used as email
attachments, are subject to the usual permissions. When a conditional paper is sent as an
email attachment, the approver must be able to open the kept version.

#### Filtering document table rows

A layout table with `rows: lines` accepts an optional `where` expression, such
as `table: { rows: lines, where: "category == 'service'", columns: [...] }`.
Both contract checks and record-backed template layout checks validate the
expression. It can name stored or computed line fields visible to the document's
audience. Read linked data through a computed line field.

Each table evaluates its expression on the document lines filtered for the viewer
and audience. Row cells, `doc.first_line`, `sum` totals and grouped totals use
only the matching lines, in document order. Notes, record-field totals and
block-level `when` still use the document record. An empty match behaves like
an empty table. Omit `where` to use every visible line.

#### Document layout options

These options are opt-in for PDF and HTML layout documents.

- `text.numbered: true` prefixes the first line of a visible, non-empty text
  block with its sequence number. Hidden and empty blocks do not advance
  the shared counter, which starts at 1 in each document.
- `header.title.size` sets the title size in points, from 5 to 48.
  `header.title.letter_spacing` takes a length such as `0pt` for normal
  spacing, independently of the title's weight.
- `page.header: { logo, text, rule, skip_first }` reserves space above
  the body. Formatted record text is right-aligned. The logo accepts an
  asset name or `{ asset, field, height }`, with an 8 mm default height.
  The file field takes precedence and can be a path through links.
  `rule: true` adds a line below the header. `skip_first: true` leaves
  the first page's header space available to the body.
- A `page.footer` map `{ text, align, rule }` reserves room below the
  body. Choose `left`, `center` or `right` (the default). The text accepts
  formatted record fields and `{page}` and `{pages}` counters.
  `rule: true` draws a line above it. The footer string remains supported.
- Both bands accept `size` (5 to 48 points) and text `color`.
  `page.header.bold_color` sets the colour of bold header text.
  With `rule: true`, `rule_color` sets the line colour and `rule_gap`
  sets the space between the line and the band's content. By default
  each band adds space between its page margin and the body.
  With `offset` set, place the top of the header that distance from the
  top edge and the bottom of the footer that distance from the bottom
  edge. The body respects the specified page margin and expands it
  as needed to clear the band by 3 mm.
- A table's `grid_color` sets borders or horizontal separators.
  `padding_x` and `padding_y` set the horizontal and vertical cell insets,
  including headers and totals. `header_align` sets visible header cells to `left`,
  `center` or `right`, with a column's `header_align` taking precedence.
  `header_size` sets the header font in points (5 to 48).
  Table-level `valign: middle` centres content vertically in headers,
  body cells and totals. `header: false` omits the header row.
  `keep_together: true` moves the entire table to the next page if it fits
  there and exceeds the remaining space. Taller tables paginate by row as usual.
  Body columns accept `fill`, `alternate_fill` (even body rows),
  text `color`, and `valign: middle`. Individual cell text lines accept
  `{ text, when, size, color, space_after }`, with sizes from 5 to 48 points.
  `space_after` adds a vertical gap below that line.
- An inline table accepts `rows` as a list of cell lists. Each row has
  one cell per declared column. A cell can be text, a list of text lines,
  or `{ value: field, money }`, using fields of the document record.
  A column hidden by `when` hides its corresponding cells.
  `where` and `total` require `rows: lines`.
- `placement: after_group` places a grouped total after the last
  rendered line of its group, even with interleaved groups. A total can
  set `fill` for its background, `color` for its text and `size` for its
  font (5 to 48 points). `prefix` is formatted text placed before each
  sum, inside the parentheses for a negative accounting value.
  `keep_with_previous: true` keeps a total with the preceding table row
  when both fit on a page.
  `money: accounting` displays negatives as `(1,234.50)` in value cells
  and their totals. A total can set its own `money` to override the
  columns' number formatting.
- A text block with `list: bullet` draws one bullet per non-empty line,
  preserving the bold labels from `|labels`. `italic: true` retains bold
  emphasis. `align: justify` also works on table body columns. It
  justifies wrapped lines except the final line of each paragraph.
  `keep_with_next: true` keeps a text heading with the next content
  when page space permits. `keep_with_previous: true` keeps a text block
  with the previous block's final content, such as a table total, when
  both fit. Explicit page breaks take precedence.
  Use `space_above` and `space_below` to set the gaps before and after
  the block. The following block's `space_above` takes precedence if
  both blocks specify the same gap. The PDF omits the gap at the top of
  a page. `rule_color` adds a thin rule below the text. An optional
  `rule_gap` adds space between the text and the rule.
  For bullet lists, `bullet_indent` sets the text indent, `bullet_offset`
  sets the marker's horizontal offset from the text block's left edge,
  `bullet_gap` spaces items apart, and `keep_items: true` keeps each
  item on one page if it fits.
- A `terms` block supports `label_fill` and `label_color` for its bold
  label cells. Use `padding_x`, `padding_y` and `valign: middle` for both columns.
- A `box` or an item in `boxes` can set `fill` for its body background,
  `color` for text, and `image` below the text. The image accepts an
  asset name or `{ asset, field, height }`, with a 12 mm default height.
  Use `border: false` to remove the ordinary frame and `padding` to set
  the content inset. A box can use `entries` in place of `title`, `text`,
  `then` and `image` to lay out content in order. Each entry can set
  `text`, `image`, `when`, `size` (5 to 48 points), `color`,
  `space_above`, `min_height` and `rule_above` (a line colour).
  Use `rule_width` for the line thickness and `rule_gap` for the space
  below it. `align_bottom: true` puts text at the bottom of its reserved
  height. A height-only entry reserves blank space. An image in an entry
  uses the same source and height options as a box image and is
  centred vertically in any reserved space. Side-by-side boxes travel
  together on a page when the group fits.

Colours use the same `#rgb` or `#rrggbb` syntax as `style.color`.
Running headers and footers repeat in PDF and browser print. The usual
asset and visibility checks apply to all fields and images.

#### Record-backed document layouts

A document with `layout_from` needs a fallback `layout` and cannot use
the free HTML `template` option. For example, under an entity's
`documents`:

```yaml
certificate:
  audience: customer
  layout_from:
    entity: Design
    source: source
    where: "kind == 'certificate' && status == 'Published'"
    sort: -updated_at
  layout: [{ text: "Certificate for {name}" }]
```

The selector names a template entity, a stored text field, an expression
over that entity's own stored and computed fields, and a sort field
(prefix `-` for descending). The engine selects the first match without
applying the caller's read rules. The source is a YAML map whose only
keys are `layout` (required), `page` and `style`. It supplies the whole
layout, page and style, with defaults for omitted page and style settings.
Audience, lines, file name and issue move come from the contract. The
fallback is used when no record matches. A selected source or render
error fails the document. The document data is filtered for the viewer
and the audience before drawing, and issue permission is checked
against the resolved layout.

A write that leaves a template matching checks its source against every
document it matches. Drafts that match no document may be incomplete.
Drawing and write failures return 422. The acting person gets detailed
diagnostics, including the source field on layout checks, only when they
may read the template record and its source field. Otherwise drawing
returns “this document's template is not valid; ask someone who manages
templates” and a write returns “this change would put an invalid document
template in use; ask someone who manages templates”. The response omits
the source field and gives the generic message once alongside any
readable diagnostics. Full diagnostics go to the server log.
`GET /api/v1/assets` includes a use from a template record only if the
caller may read the document entity, the template record and its source field.
It skips uses from documents whose layout cannot be
resolved and lists those documents in `unresolved` as `Entity.document`,
without diagnostics.

During validation and proposal, callers with `all_data` receive the
complete check and its diagnostics. Other callers receive detailed refusals
for breaking a template selected by the live contract if they can read its
record and source field. An unreadable live layout does not affect the
proposal response. The report tells the caller that the owner's approval
checks templates in use. Rebase checks the live selection too. Its stale note
shows details only to viewers with
`all_data`. Notifications use the generic message. Approval, rollback
and loading a changed contract from disk run the complete check.
Template diagnostics from scratch contract tests also require `all_data`
in proposal reports.

Each kept version preserves its bytes and its template entity, id and
version. The API shows provenance for a kept version only when the
caller can open the document and read the template record. Draft
document metadata uses the same record read check.

`GET /api/v1/documents?entity={template-entity}&template={template-id}`
and MCP `list_documents` with `entity` and `template` return `{items}`
for a saved template record. Each item describes a document bound to that
entity by `layout_from`: `entity`, `doc`, entity `title`, `document_title`,
`in_use`, `valid`, `errors` (an array of messages), and `current` (`{id,
version}` of the selected template if the caller can read it, or `null`
when it is unreadable or the document uses its fallback). Documents are
included only for entities the caller may read and bindings whose source
field they may read. The list keeps bindings whose `where` is true for the template as saved or with its lifecycle field set to any declared state, and returns all readable bindings if none match.
If a binding's `where` or `sort` reads a hidden template field, including
through a computed field, the list returns every readable binding of that
template entity. For each binding, `in_use`, `valid` and `current` are `null`
and `errors` is empty.
A missing or unreadable template record, or an entity
with no readable source binding, returns 404. The request is read-only.

`GET /api/v1/documents/{Entity}/{id}/{doc}?template={template-id}` and
MCP `get_document` with `template` preview a record using a template
of the entity named by `layout_from`. The caller must be able to read
both records and the template's source field or receives 404. Combining
`template` with `version` is refused. The preview is never kept and each rendered page carries a
DRAFT banner. REST supports HTML, PDF and JSON. Assets marked
`use: documents` are withheld unless the selected preview template is
the one currently in use. A grey box with the asset title replaces
the image, with a warning in the response. The 422 response includes
all layout check messages.

#### Worked example: a two-page proposal

In a contract, bind a proposal to a published design and set a fallback.
The example uses only fictional sample data.

```yaml
entities:
  Design:
    fields:
      published: { type: bool, default: false }
      source: { type: text }
  Proposal:
    fields:
      reference: { type: text }
      client: { type: text }
      contact: { type: email }
      show_proposal: { type: bool, default: true }
      scope: { type: text }
    documents:
      proposal:
        audience: customer
        when: show_proposal
        lines: { entity: ProposalLine, via: proposal, sort: position }
        layout_from: { entity: Design, source: source, where: published, sort: -updated_at }
        layout: [{ text: "Proposal {reference} for {client}" }]
  ProposalLine:
    fields:
      proposal: { type: ref, entity: Proposal }
      position: { type: number }
      phase: { type: text }
      description: { type: text }
      amount: { type: money }
      included: { type: bool, default: true }
```

Save the following YAML in a draft `Design.source`. The cover has no
running header. The schedule starts on page two and the table can carry
on to more pages, with repeated column headings in PDF.

```yaml
page:
  size: A4
  header: { text: ["**Example Studio**", "Proposal {reference}"], rule: true, skip_first: true }
  footer: { text: "{reference} · Page {page} of {pages}", align: center, rule: true }
style: { color: "#27465b", gap: 4mm }
layout:
  - header: { title: { text: "Proposal {reference}", size: 28, letter_spacing: 0pt } }
  - text: "Prepared for {client} · {contact}"
  - text: { text: "{scope}", list: bullet, keep_items: true }
  - page_break
  - text: { text: "**Schedule of work**", numbered: true, keep_with_next: true }
  - table:
      rows: lines
      where: included
      grid_color: "#b5c9d4"
      columns:
        - { title: Work item, value: description, align: justify, alternate_fill: "#eef5f7" }
        - { title: Amount, value: amount, money: accounting, width: 32mm, color: "#27465b" }
      total:
        label: "{phase} subtotal"
        group: phase
        placement: after_group
        sums: { amount: sum }
        fill: "#e0edf2"
        keep_with_previous: true
  - text: { text: "Amounts shown in example currency units.", italic: true, keep_with_previous: true }
  - box:
      border: false
      padding: 3mm
      entries:
        - { text: "**Approved by**" }
        - { min_height: 14mm }
        - { text: "{client}", rule_above: "#27465b", rule_gap: 2mm }
```

Create a proposal with reference `EX-0101`, client `Example Workshop`,
contact `workshop@example.test` and two scope lines, “Prepare a sample
inventory” and “Deliver a walkthrough”. Create two linked lines in the
`Setup` phase, “Inventory draft” for 250 and “Sample credit” for -50,
at positions 1 and 2. The second amount prints as `(50.00)` and the
subtotal as `200.00`. Open the saved design, choose the proposal in
**Preview**, and compare it with the current layout. Set the design's
`published` field to true when ready to use it. Setting
`show_proposal` to false hides the draft for that proposal.

**Compatibility over time (REST + MCP).** `/v1` is the engine's API shape, not the contract's; contract changes never create `/v2`. Instead, breaking CRs MUST use **deprecation aliases**:

```yaml
fields:
  deal_value: { type: money, was: amount, deprecated_alias: { name: amount, since: "2026-12-01", sunset: "2027-03-01" } }
commands:
  win_deal:
    was: close_deal
    deprecated_alias: { name: close_deal, sunset: "2027-03-01" }
```

- Until sunset the bundle serves the old name as an alias: REST field/route, MCP tool (`close_deal` → description prefixed "DEPRECATED, use win_deal"), webhook payload field.
- Responses using aliases carry `Deprecation` and `Sunset` headers (REST) and a warning in tool results (MCP).
- Removing an alias after sunset is a separate `breaking` CR whose impact report lists clients that called the alias in the last 30 days (from audit).

### 9.2 MCP

**Protocol target [VERIFY in M0]:** MCP revision **2026-07-28** (sessionless; no initialize handshake; server-to-client questions are multi round-trip `input_required` results instead of server-initiated elicitation; change notifications only to clients that open a `subscriptions/listen` stream; `tools/list` carries `ttlMs` and `cacheScope`). Fallback: **2025-11-25** for clients that haven't upgraded. Implemented with `rmcp` (supports 2025-06-18, 2025-11-25 and 2026-07-28 as of v3.12).

- **Transports:** stdio (local) and streamable HTTP (cloud).
- **Capabilities:** `tools`, `resources` (contract docs, glossary). Prompts deferred.
- **Change requests** (build scope): `list_changes {limit?, offset?}` returns a light page when either argument is given. Give `limit` to keep the answer small and pass `next_offset` to read the next page. With no arguments it returns up to 200 changes with their reports. `get_change {id, contract?}` returns one change and its report, with the proposed contract and its test cases included when `contract` is true. Reports are redacted for the viewer.
- **Tool generation (use level):** one tool per command (`close_deal`), per view (`view_pipeline_by_stage`), plus generic `search_<entity>`, `get_<entity>`, `explain_value`, `explain_access`, `describe_entity`. Input schemas are JSON Schema from the contract; descriptions come from `description`/`why`.
- **Tool list varies by authorisation, never by connection:** the list is computed from (token scopes ∩ user policies ∩ client allowlist keyed on the token's `client_id`) and the active bundle. `cacheScope` is per-principal; `ttlMs` short (default 60 s) so swaps propagate even to clients not listening.
- **Tool annotations:** reads `readOnlyHint: true`; delete or `confirm: true` commands `destructiveHint: true`; `idempotent: true` → `idempotentHint: true`; all `openWorldHint: false`. Annotations are hints for clients; the server never relies on them for safety.
- **Tool budget:** v1 uses the per-client tool allowlist (§8.7) and MUST keep generic tools available so clients with tool limits still work; selectable toolsets in v1.1. **[VERIFY]** practical tool-count limits in major clients.
- **Files** (use scope, the caller's own rights): `upload_file {name, mime, content_base64}` is `POST /api/v1/files` from base64 (same checks, same pending file only its uploader can see or attach, same storage and answer `{id, name, mime, size, sha256}`); the file is attached by setting a `file` field to its id with `create_record`/`update_record`, where the field's `accept` and `max_mb` are checked. A field with `reuse: true` also takes the id of a file attached to another record that the caller may read now (record and field): it is linked in `_file_links`, never copied or moved; removing it from the field, clearing the field or deleting the record removes only the link; the file is readable through any live link by whoever may read that record field; links already in the field pass later writes unchecked (one whose owner let go of the file reads as missing). Any other borrowed id is `invalid_file`, identical to an unknown id. `create_upload_link {name, mime?}` is `POST /api/v1/uploads`: a one-time url the caller's own code tool sends the raw bytes to, so a file need not pass through the model as base64. `list_files {q?, type?, kind?, entity?, sort?, limit?, offset?}` is `GET /api/v1/files` (same answer, same checks; an unknown argument is refused): a listed `file_id` can go into a `reuse` field; a kept document version (`source: document`) is attached through its `attach_document` ref. `reuse` must be true or false and is refused on a connector field (`from`). The decoded file must be within `KEELSON_MAX_UPLOAD_MB` (`too_large`); the whole request stays within the same request-body limit, so over HTTP a file can be about 3/4 of it (the limit is not raised for `/mcp`: the body is read before sign-in). Refusals: `invalid_base64`, `empty_file`, `required`, `files_not_configured`. `read_file {id}` passes exactly the check of `GET /api/v1/files/{id}` (record and field readable, or the caller's own pending file), refusing anything else as `not_found` like a missing id; it returns the description as text, then an `image` block for PNG/JPEG/GIF/WebP (sniffed from the bytes), a text resource for text, JSON, XML and CSV, else a `blob` resource; over 5 MB, only the description and a note to use REST. On a host that fetches bytes asynchronously (R2) it refuses with `fetch_needed` and the host runs it again. `get_document {entity, id, document, version?, preview?, template?}` is `GET /api/v1/documents/{Entity}/{id}/{doc}?format=pdf` (same checks and refusals: record readable, `may_open` for a kept version, `pdf_not_available` for a template): the description as text (`name`, `size`, `version`, `draft`, `warnings`), then the PDF as a `blob` resource; over 5 MB, only the description and the REST address; `fetch_needed` on an asynchronous host as for `read_file`.
- **Merge** (use scope): `preview_merge {entity, keep, drop}` (read-only) and `merge_records {entity, keep, drop, confirm_token}` (destructive) are the two steps of §4.12.2; a key may preview but not confirm.
- **Build tools** (only with build scopes): `explain_contract`, `propose_change`, `propose_ui_change`, `validate_change`, `simulate_impact`, `preview_change`, `generate_tests`, `generate_sample_data`, `check_policy`, `get_change_request`, `list_change_requests`. There is **no** `apply_change` tool.
- **Approval is never completed over MCP (C5).** Elicitation responses are produced by the client and can be automated, so they don't prove a human. `request_approval(cr_id)` returns an `input_required` result in **URL mode** pointing to the Keelson UI approval page for that CR; the human approves there (authenticated session, typed confirmation where required), and the server verifies the approval record. The MCP client only learns the outcome.
- **Swaps:** on bundle swap the server emits `notifications/tools/list_changed` on open `subscriptions/listen` streams. Each tool call is pinned to the bundle active when it starts. A call to a tool removed by a swap returns a retryable error telling the client to refresh the tool list (deprecated aliases avoid this for renames, §9.1).
- **Confirmations for `confirm: true` commands:** first call returns an `input_required` result with a preview of the effects; the client re-calls with the confirmation. This is a UX safeguard, not a security control; policies are the control.

### 9.3 Webhooks

- Subscriptions: event types + optional CEL filter + target URL + secret.
- Signing: **Standard Webhooks** scheme (HMAC-SHA256 over id.timestamp.body).
- Delivery from outbox: exponential backoff for 24 h, then dead-letter; replay endpoint.
- Payload: CloudEvents JSON, includes `keelsoncontracthash`.

## 10. Built-in UI

Scope: **grid, form, record view, command buttons, Explain, Build panel, Settings**. Nothing else.

- Renderer: TypeScript/React SPA built in `ui/`, embedded in the binary, talks only to REST (`/meta/ui`, entity routes). Grid component: open-source data grid (Glide Data Grid or AG Grid Community) **[DECISION]**.
- Everything renders from defaults derived from the contract; `ui.yaml` only adjusts.

```yaml
ui:
  Deal:
    grid:
      columns: [name, company, stage, amount, weighted_value, owner, close_date]
      default_sort: "close_date asc"
      views:
        - { name: "My open deals", filter: "owner == principal.user_id && !(stage in ['won','lost'])" }
        - { name: "Closing this month", filter: "close_date >= start_of_month(today) && close_date <= end_of_month(today)" }
    form:
      sections:
        - { title: Details, fields: [name, company, amount, probability, close_date] }
        - { title: Internal, fields: [cost] }
    record:
      related: [Activity, Task]
      commands: [close_deal, lose_deal, apply_discount]
```

An entity may declare `sections: [{ title: Details, fields: [name, amount], folded: true }]` in the contract to group its read view and edit form. Each section needs a unique, non-blank title and a non-empty list of declared fields or computed values; a field may appear only once. Unsectioned fields come first, followed by sections in order. Read sections start open unless `folded: true`; unreadable fields and empty sections are omitted.

On create, a field with `fill_from` shows its hint when the source link is
set. For an unconditional fill, the form drops the required marker while
the link is set. The server still checks whether the field can be filled.

An open template record has a **Preview** card when the source field is
visible. It shows layout errors and can render the saved source on a
selected record. When the template is outside the current selection, the
reader can compare it side by side with the current layout. Save edits to
the source before previewing them.

An entity may declare `card: { title, subtitle, amount, badge, meta }` for how a record shows as a card in a list on a phone. Each names a declared field or computed value: `subtitle` and `meta` take one or two, `amount` must be money or a number, and no part may be a file. `meta` is a small line under the subtitle with each value after its label; empty values are dropped. `/api/v1/meta` gives the card with only the names the caller may read (`null` without one). Without `card`, a front-end derives the card from `label` and `list` and shows no meta line. MCP `list_records` called without `fields` or `all_fields: true` on an entity with a `card` returns only the card's readable fields, the `label` fields and `currency` beside a money amount, and names them under `summary`; REST lists are unchanged.

Rules:
- Field visibility always follows policies (a field the user can't read never renders, whatever `ui.yaml` says).
- **Personal saved views** are stored per user in `keelson_user_views (id, user_id, entity, name, filter, columns, sort)` and managed via `GET/POST/PATCH/DELETE /api/v1/me/views`. Filters are validated against the SQL-translatable subset. No approval needed.
- **Bulk import** (CSV/XLSX) runs `create_<entity>` per row in batches with a per-row error report; nothing bypasses the kernel.
- **Export** (CSV/XLSX) streams the current grid query through the list API, so row filters and field masks apply; exports are audited.

## 11. Change management and hot reload

### 11.1 Change request object

```json
{
  "id": "cr_01J...",
  "env": "production",
  "base_hash": "sha256:9f2c…",
  "title": "Add deal probability and stale big-deal follow-up",
  "author": { "principal": "ai_client:claude", "acting_for": "user:jazz" },
  "diff": { "...": "JSON Patch on normalised effective contract (layer-scoped)" },
  "layer": "acme",
  "class": "additive",
  "migration_plan": [ { "phase": "expand", "sql": "..." }, { "phase": "backfill", "...": "..." } ],
  "tests": [ "..." ],
  "validation": { "compile": "ok", "tests": "ok", "dry_run": "ok", "policy_check": "ok" },
  "impact": { "records_affected": { "Deal": 12 }, "api_compat": "compatible", "tools_added": ["..."] },
  "summary_plain": "Adds a Probability field (default 10%) ...",
  "status": "awaiting_approval",
  "approvals": []
}
```

### 11.2 Lifecycle

`draft → validating → (invalid | awaiting_approval) → approved → deploying(expand → swap → backfill) → live → (contract_pending → contracted) | rolled_back | rejected | stale`

- A proposed change records its `base_version`. On native servers, when a new
  version goes live, a background job merges the change from that base to the
  newest contract, merges any carried tests by name, validates the result,
  and runs the tests again. The API shows `updating: true` while it waits for
  this work. Approval waits for the new report, which records its first and
  latest base versions in `report.rebased`. After reviewing the updated
  report, the owner must send the change's `base_version` from that response
  in `POST /api/v1/changes/{id}/approve`. An omitted or outdated version
  returns `409 change_updated`. Proposals that have never been rebased can
  still be approved with an empty body.
- A conflict, invalid merge, missing base or change already present in the live
  contract makes the proposal `stale`, with the reason in `note`. Test failures
  appear in the report for the owner to review. On the Worker, trying to
  approve a change based on an older version still makes it stale.
- Only one CR deploys per environment at a time (environment lock).

### 11.3 Classification

| Class | Examples | Approval | Migration | API |
|---|---|---|---|---|
| `ui` | grid columns, form sections, contract-level saved views, labels, which commands appear on the record view | 1 approver with `build:approve` | none | none |
| `logic` | computed (virtual), decision tables, guards, automations, views, **any policy change** (including "show button to managers only"), descriptions | 1 approver; access-widening changes flagged prominently | none | compatible unless tool/route removed |
| `additive` | new entity, field, rollup, relation, command, event, index, stored computed | 1 approver | expand (+ backfill) | compatible |
| `breaking` | drop/rename field, change type, tighten invariant on existing data, remove command/view/state, event payload change | Owner approval; contract phase needs a second, separate approval after the grace period | expand → backfill → contract | requires deprecation aliases (§9.1) |

**Self-approval rules** (one person can be proposer and approver, e.g. single-owner SMEs):
- `ui`, `logic`: allowed immediately.
- `additive`: allowed after a 10-minute cooling-off from proposal (cancel any time).
- `breaking`: expand phase allowed after 10-minute cooling-off with typed confirmation; contract phase only after the grace period (minimum 7 days) with a second typed confirmation.
- An AI client is never an approver, even when acting for an approver user.

Renames MUST be declared (`was:`); an undeclared remove+add of same type is classified `breaking` and the validator suggests `was:`. Tightening an invariant is `breaking` if any existing record violates it (validator counts violators during dry run).

### 11.4 Validation pipeline

1. Schema-validate and merge layers.
2. Compile bundle (types, expressions, decisions, policies, SQL translatability).
3. Classify; generate migration plan; lint DDL safety.
4. Run contract tests (in-memory).
5. **Dry run [DECISION, v1 = simple]:**
   - Apply the migration plan to a **scratch database with the current schema and no production data** (Postgres: temporary database or schema; SQLite: in-memory/temp file), then run contract tests.
   - Run a **read-only scan on production** (read-only transaction) for data-dependent checks: invariant violators for tightened invariants, rows needing backfill, uniqueness conflicts for new `unique`, table sizes for lock-risk warnings.
   - Report timing as an estimate from table sizes, not a guarantee.
   - Provider branching (Neon, Supabase) as a `branching` storage capability is v1.1.
6. Impact analysis: affected record counts, invariant violators, policy diff (who gains/loses access), API/MCP compatibility.
7. Produce `summary_plain` (AI-written from the structured diff, with the structured diff always shown alongside).

### 11.5 Deploy and hot swap

```
expand:   apply expand steps (online-safe DDL)
swap:     write new row in keelson_contract_versions, set env.active_version (single UPDATE)
          → NOTIFY keelson_contract_changed (Postgres) / in-process signal (SQLite)
          → every instance: load, compile, ArcSwap::store(new Arc<Bundle>)
          → MCP: notifications/tools/list_changed;  REST: new OpenAPI
backfill: background job in batches (configurable batch size, throttled), progress in CR
contract: only after grace period + separate approval: enforce constraints, drop old columns
```

- During rollout, instances may briefly run different versions; expand-first guarantees both versions work against the schema.
- **Multi-instance notes for v1.1:** `LISTEN` needs a **direct** (session-mode) connection; it does not work through transaction-mode poolers (e.g. PgBouncer transaction mode, Supabase pooler port 6543, Neon pooled endpoints) [VERIFY per provider]. Notifications are lost during reconnect, so each instance re-reads `active_version` on every (re)connect and on a periodic poll. Each instance verifies its compiled bundle hash against the stored hash and reports it to a `keelson_instances` heartbeat table, which the deployer uses to confirm the rollout.
- **v1 production runs a single active engine instance** (optionally with a cold standby). The `LISTEN/NOTIFY` fan-out and per-instance swap are specified so multi-instance can be enabled in v1.1; until then the instance that deploys is the only one swapping. If compile of the new version fails, the old bundle stays active and the CR goes to `deploy_failed`.
- **Drift handling for long-running items.** Pending approval ops and scheduled jobs store the contract hash and the command input schema hash they were created under. On execution they run under the **current** bundle and re-validate preconditions and invariants. If the command no longer exists, its input schema changed incompatibly, or it is deprecated past sunset, execution fails with `ContractDrift`, the item is marked `drifted`, and the owner is notified. Nothing is silently re-interpreted. Outbox events are delivered as created (§4.10).

### 11.6 Rollback

- `ui`, `logic`: set `active_version` back to previous; instant.
- `additive`: same; added columns remain unused (harmless) and are cleaned up by a later CR if wanted.
- `breaking`: before contract phase, rollback = swap back (old columns still exist, dual-written during grace period). After contract phase, rollback requires restore from backup — this is why contract phase is delayed and separately approved.
- **Rolling back an older change when later CRs exist** ("undo yesterday's change") creates a **revert CR**: the inverse diff of that CR applied on the current version, classified and validated like any other CR. Swap-back is only used for the most recent CR.

### 11.7 Local dev mode

`keelson dev` watches contract files: on save → validate → compile → swap into `local` environment, applying expand steps automatically (no approval in dev). Destructive steps require `--allow-destructive`.

## 12. Build mode and AI

### 12.1 Shape

Build mode = AI chat + live preview + plain-language diff + approve/rollback, with a **"Show contract"** toggle for developers (YAML, diff, tests, migration plan). Same CR object whether the change came from chat, the YAML editor, the CLI or an external MCP client.

### 12.2 Agent loop

- `keelson-build` runs a tool-use loop against an AI provider through a `ModelProvider` trait. Default: Anthropic Messages API (Claude). Others via adapters (OpenAI-compatible, local models).
- Tools available to the loop = Build tools (§9.2) + read-only use tools, executed under the **human user's** principal and scopes.
- System context given to the model: contract format summary, glossary, effective contract (filtered by principal and data-sharing level), change-class rules, house style for descriptions/tests.
- The loop ends by producing a CR (or an answer). It cannot apply.

### 12.3 Simulation

`simulate_impact(cr_draft, sample?)` takes an unsaved CR draft (same structure as a CR: layer-scoped JSON Patch, not persisted) and evaluates proposed expressions/decisions/policies against current records (read-only, in the user's permission scope) and returns counts and examples. For large tables it samples and states the sample size.

### 12.4 Preview

`preview_change(cr)` creates environment `preview/<cr-id>` = scratch storage + new bundle in its own `ArcSwap` slot, served on a separate port/sub-host; the UI opens it side by side with live. Preview environments expire (default 24 h).

**Preview data:** the scratch database is filled with **synthetic sample data** generated from the contract (field types, enums, refs, lifecycles; respects invariants), optionally guided by AI for realistic names (`generate_sample_data` Build tool). Production data is never copied into previews in v1. This also covers new apps with no data yet (I-02).

### 12.5 AI data-sharing levels (Settings)

| Level | What the provider sees |
|---|---|
| `schema_only` | contract, glossary, aggregated counts |
| `masked_sample` (default) | + up to N sample records with `pii`/`sensitive` fields masked |
| `full` | + real records within the user's permissions |

Every model call is logged (prompt hash, tool calls, tokens, provider, level), not full content by default **[DECISION]**.

## 13. Explain and trace

### 13.1 Trace model

```json
{
  "trace_id": "tr_...",
  "kind": "computed|invariant|guard|decision|policy|command",
  "subject": "Deal:01J.../weighted_value",
  "contract_hash": "sha256:9f2c…",
  "steps": [
    { "op": "expr", "source": "computed.weighted_value", "expr": "amount * probability / 100",
      "bindings": { "amount": "100000.00 MYR", "probability": 30 }, "result": "30000.00 MYR" },
    { "op": "decision", "source": "decisions/discount_approval", "matched_rows": [3],
      "inputs": { "discount": 20, "tier": "silver" }, "output": { "approval": "owner" } },
    { "op": "policy", "decision": "deny", "determining": ["hide_cost"], "reason": "field read restricted" }
  ]
}
```

- CEL tracing: implemented by evaluating sub-expressions through an instrumented wrapper (the `cel` crate has no trace hooks; Keelson re-evaluates the public AST node by node in explain mode only — explain is not on the hot path).
- ZEN: engine supports trace output of evaluated nodes/rows.
- Policy: the compiled action/field tables return the policy ids that allowed or denied (determining policies).
- Traces are redacted by the viewer's field mask before return.

### 13.2 Explain surfaces

UI "Explain" button, REST `/explain/*`, MCP `explain_value`, `explain_access`, `explain_contract`. AI phrasing is optional; the structured trace is always available.

## 14. Audit and observability

- `keelson_audit`: append-only; `(id, at, principal, acting_for, surface, client_id, action, entity, record_id, changed_fields (names, not values by default), contract_hash, cr_id, trace_id, ip)`. Value capture per field configurable; PII values never stored in audit.
- Audited actions: every command (incl. generated CRUD), approval decision, explain request, Build tool call (propose, simulate, preview, approve, reject, rollback), AI model call metadata, login, key/client/settings change.
- Tamper evidence (hash chain) deferred to v1.1.
- OpenTelemetry traces/metrics/logs; key metrics: command latency, error rate by code, outbox lag, job lag, bundle compile time, swap events, MCP calls by client.
- Health: `/healthz` (process), `/readyz` (storage reachable + active bundle loaded + version).

## 15. Environments, packaging, CLI

### 15.1 Profiles

| Concern | `local` | `cloud` |
|---|---|---|
| Storage | SQLite file | Postgres (Supabase, Neon, RDS, self-hosted Malaysia) |
| MCP | stdio (+ optional localhost HTTP) | streamable HTTP + OAuth 2.1 resource server |
| Auth | owner token | OIDC JWT validation, API keys |
| Events / jobs | in-process worker | outbox + `SKIP LOCKED` worker (single instance in v1; multi-instance v1.1) |
| Contract change signal | in-process | `LISTEN/NOTIFY` (+ polling fallback) |
| Files | local dir | S3-compatible, region-pinned |
| Secrets | `.env` | env / secret manager |
| Approvals | optional in `dev` | required |

Environments: `local`, `preview/*`, `staging`, `production`.

**Promotion:**
- staging → production = a CR on production whose diff is the extension-layer diff between the two environments.
- **local → cloud (first deploy, I-03):** `keelson propose --env production --from local` creates a CR against the target. If the target is empty, the CR is a full `additive` create. Local dev history is not carried over (dev mode has no CRs); the cloud environment's history starts at this CR.
- **Data** is not promoted by default. `keelson export --data` / `keelson import --data` move records through the kernel's typed import (so SQLite TEXT decimals and ISO dates are parsed into proper Postgres types and validated).
- **Import merge lines:** an import line with `"merge": true` changes an existing record: only the fields it gives are set, the version goes up by one, `created_at` is kept, and a file field it gives swaps only that field's files. It fails when the id does not exist and refuses `created_at`/`version`. Types, `unique` and numbering are checked on the merged record and series are raised; no rules run (as for any import line). Audit action `import merge: <fields>`; `keelson import --actor <name>` sets the audit actor of an import (CLI only, a label). Used to top up records imported earlier with later changes from the old system (docs/import.md).

### 15.2 Packaging

- Static binaries: Linux x86_64/arm64 (musl), macOS arm64/x86_64, Windows x86_64.
- Container: distroless image; stateless; horizontal scale.
- Distribution: GitHub releases, Homebrew, `cargo install`, GHCR container. (`npx` shim deferred.)
- WASM build of `keelson-contract` + `keelson-compiler` for in-browser validation is deferred to v1.1; crate boundaries keep it possible (no storage deps in the compiler).

### 15.3 CLI

```
keelson init [--template crm]       create contract + local env
keelson dev                         run local server with hot reload
keelson validate                    schema + compile + tests
keelson diff [--env production]     effective contract diff + classification
keelson propose --env production    create CR from local changes
keelson cr list|show|approve|reject|rollback
keelson migrate status              migration phases per env
keelson test                        run contract tests
keelson explain <entity>/<id>/<field>
keelson export --format json        normalised effective contract
keelson upgrade-format
keelson serve --profile cloud
```

## 16. Extension points

| Extension point | Trait / mechanism | v1 implementations |
|---|---|---|
| Storage engine | `StorageAdapter` (+ `Dialect` for sea-query) | Postgres, SQLite |
| File storage | `FileStore` | local dir, S3-compatible |
| Authentication | `Authenticator` → `Principal` | owner token, OIDC/JWT, API key |
| AI provider | `ModelProvider` | Anthropic; OpenAI-compatible adapter |
| Event sink | `EventSink` | webhooks, internal; later: NATS/Kafka/SQS |
| Secret source | `SecretSource` | env, file; later: cloud KMS/secret managers |
| Field types | `FieldTypePlugin` (validation, SQL mapping, UI hint, CEL type) | built-ins (incl. `ic_number`, `money`) |
| Functions (later) | WASM component, pure, fuel-limited, declared in contract with input/output types and tests | none in v1 |
| Templates | Contract layers (semver), published as git repos or archives | `crm` |
| UI renderer | Any client consuming `/meta/ui` + REST | built-in React renderer |

Rules for extensions:
- Adapters and plugins are compiled in (Cargo features) in v1; dynamic loading is not supported (safety and portability).
- The contract format never depends on a specific adapter; adapter-specific settings live only in the storage/settings profile.
- A contract that uses a non-core field type MUST declare it in `requires:` (§4.15). The published JSON Schema covers core types only; plugin types publish their own schema fragment. The WASM validator loads only core types and reports plugin-typed fields as "not validated here".
- **`ic_number` ships as the first plugin**, not a core type, to prove the extension point. `FieldTypePlugin` is marked unstable (internal API) until v1.1.

```rust
pub trait FieldTypePlugin: Send + Sync {
    fn id(&self) -> (&'static str, u32);                     // ("ic_number", 1) → requires: fieldtype:ic_number@1
    fn json_schema(&self, opts: &FieldOpts) -> serde_json::Value; // used for input validation, OpenAPI, MCP tool schemas
    fn validate(&self, v: &Value, opts: &FieldOpts) -> Result<(), FieldError>;
    fn sql_type(&self, dialect: Dialect, opts: &FieldOpts) -> ColumnType;
    fn encode(&self, v: &Value, dialect: Dialect) -> Result<SqlValue>;   // storage encode
    fn decode(&self, raw: SqlValue, dialect: Dialect) -> Result<Value>;  // storage decode
    fn cel_type(&self) -> CelType;
    fn sql_operators(&self) -> &[Op];                        // which ops are SQL-translatable (eq only, range, prefix…)
    fn ordering(&self) -> Option<Ordering>;                  // sortable or not
    fn cast_from(&self, from: &FieldTypeRef) -> Option<CastExpr>; // for type-change migrations
    fn mask(&self, v: &Value) -> Value;                      // e.g. "******-**-1234"
    fn ui_hint(&self) -> UiHint;
    fn implies_flags(&self) -> FieldFlags { FieldFlags::empty() } // e.g. PII
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    async fn run(&self, req: ModelRequest, tools: &[ToolSpec]) -> Result<ModelStream>;
    fn name(&self) -> &str;
}
```

## 17. Security and PDPA

- Default deny everywhere; scopes cap tokens; build tools hidden without build scope; no apply tool for AI.
- Kernel is the single enforcement point; single-tenant deployments isolate clients physically (RLS arrives with multi-tenancy).
- Secrets never in the contract; referenced as `${secret:NAME}`.
- PII: `pii` flag drives masking in UI for roles without access, exclusion from audit values, masking in AI context, optional column encryption, retention enforcement.
- PDPA 2010: data residency via storage profile region; AI provider data-sharing level explicit; data export (`keelson export --data`) and deletion workflows for data subject requests.
- Supply chain: `cargo audit`/`cargo deny` in CI, SBOM per release, signed releases.
- Webhook targets: SSRF protection (deny private ranges unless allowed in cloud profile).
- Rate limits per principal and per MCP client.

## 18. Non-functional targets (targets, not measured)

| Metric | Target |
|---|---|
| Simple command p95 (Postgres, same region) | < 50 ms engine overhead |
| List/read p95 (page 50) | < 100 ms engine overhead |
| Bundle compile (contract ~50 entities) | < 500 ms |
| Swap propagation across instances | < 5 s |
| Binary size | < 60 MB including UI |
| Local cold start | < 1 s |
| Outbox delivery lag p95 | < 2 s |

## 19. Milestones

| M | Deliverable | Proves |
|---|---|---|
| M0 Spike (3–4 wks) | Verify: (1) `cel` decimal `Val` + prototype type-checker incl. mixed int/decimal; (2) SQLite scaled-integer money + property tests CEL vs Postgres vs SQLite; (3) rmcp on MCP 2026-07-28 with `input_required` approval-by-URL, `subscriptions/listen`, 2025-11-25 fallback; (4) home-built resource-server middleware against 2 IdPs + Claude/ChatGPT connectors; (5) zen `decide()` hoisting + rejecting function/HTTP nodes; binary size with zen; (6) sqlx + sea-query dynamic schema; (7) PG online DDL sequence incl. invalid-index recovery; (8) outbox lease + duplicate-delivery test; (9) WASM build feasibility of the compiler crate | technical risks |
| M1 | contract + compiler + **CEL type-checker** + CLI validate/diff/test; JSON Schema published | contract format |
| M2 | kernel + SQLite adapter + REST + MCP stdio; CRM template runs locally | engine core, I-01 |
| M3 | Postgres adapter + migrations (expand/backfill/contract) + hot swap | C3, I-20 base |
| M4 | policies + auth (OIDC, API keys) + scopes + MCP HTTP | I-12, I-30, I-31 |
| M5 | events, automations, scheduler, webhooks | I-13 |
| M6 | change requests, dry run, approvals, rollback, explain/trace | I-11, I-20, I-24 |
| M7 | built-in UI (grid, form, record, Build panel) + AI agent loop | I-02, I-10, I-22 |
| M8 | regeneration test on 3 real apps; open-source launch | validation plan |

## 20. Risks and open questions

| # | Risk / question | Mitigation / next step |
|---|---|---|
| R1 | CEL ↔ SQL semantic mismatch (null, decimal, timezone) | Restrict subset; property tests comparing in-memory vs SQL results (M0) |
| R2 | Policy model too limited without ABAC/record-dependent field rules | v1 role + row-filter model; designed to compile to Cedar in v1.1 if needed |
| R3 | MCP tool explosion on large contracts | generic tools always present; per-client tool allowlist (v1); toolsets (v1.1) |
| R4 | MCP auth interop varies by client/IdP | publish tested IdP + client matrix |
| R5 | Online migrations on large Postgres tables | lock_timeout, concurrent index, NOT VALID constraints, throttled backfill; size warnings in impact |
| R6 | Dry run without provider branching is only approximate | label results "sampled"; recommend branching-capable providers for production |
| R7 | Approval fatigue → rubber-stamping | class-based approval weight; highlight access-widening and breaking changes; impact numbers up front |
| R8 | Contract format lock-in / churn | JSON Schema, format versioning, upgrade tool, N-1 support |
| R9 | Rust hiring and velocity | small core team, TS for UI, language-neutral contract and tooling |
| R10 | Platform absorption (Supabase/Convex/Anthropic ship similar) | open source + BaaS-neutral; value in contract standard, templates, delivery |
| Q1 | Self-approval for single-person teams | **Resolved:** see §11.3 self-approval rules |
| Q2 | Record-dependent field rules (e.g. hide cost after won) in v1? | defer to v1.1 |
| Q3 | Multi-tenant hosted offering | **Resolved for v1:** single-tenant per deployment (§7.4); multi-tenancy v1.1+ |
| Q4 | Licence and governance | Apache-2.0 + DCO proposed |


---

## Appendix A. Review log (v0 → v0.1, 28 Nov 2026)

Two independent reviews were run on v0: one for extensibility/architecture, one for technical feasibility (verified against crates.io, docs.rs, the MCP spec, Postgres and SQLite docs). Main changes:

| Area | Change |
|---|---|
| Layers (§4.14) | Stable element keys, `x-keelson-merge` annotations, CRs target one layer, template upgrade as 3-way merge |
| Versioning (§4.15) | Content hash is version identity; semver contract format; `x-` ignored; `requires:`; reserved `functions:`/`tenancy:` |
| Events (§4.10, §11.5) | Versioned event types; payload changes are breaking with dual emission; drifted pending ops fail with `ContractDrift` |
| Compatibility (§9.1) | Deprecation aliases with sunset instead of `/v2` paths; environment bound per deployment |
| MCP (§9.2) | Rewritten for MCP 2026-07-28 (sessionless, `input_required`, `subscriptions/listen`, `ttlMs`/`cacheScope`) with 2025-11-25 fallback; approval only in UI via URL-mode |
| Auth (§8.2) | Resource-server middleware built in-house (rmcp auth is client-side); Client ID Metadata Documents over DCR |
| Policy (§8.4) | Cedar deferred; analysis by enumeration; approvals live in commands; Users/Teams system entities + claim mapping (§8.5) |
| Tenancy (§7.4) | v1 single-tenant per deployment; `TenantResolver` reserved; column encryption and audit hash chain to v1.1 |
| Types (§4.3) | SQLite money/decimal as scaled INTEGER; decimal p ≤ 28; `pii` vs `sensitive` defined; partial unique index with soft delete; `ic_number` as first plugin |
| Expressions (§5) | `cel` crate (successor of `cel-interpreter`); Keelson builds type-checker, decimal type and tracing; `decide()` hoisted; CEL syntax fixed (`!(x in [...])`) |
| Rollups (§4.5.1) | New: cross-record aggregates (e.g. `last_activity_at`) maintained in-transaction |
| Runtime (§6) | FOR SHARE on guard-read rows, optional SERIALIZABLE with retry, effect-vs-field-policy semantics, outbox leases, automation idempotency keys, race-free jobs, housekeeping, ref batch loading |
| Migrations (§7.5) | Invalid-index recovery, volatile-default handling, PG18 path, SQLite PRAGMA order |
| Change mgmt (§11) | Class table fixed (policy changes = logic), self-approval rules, simple dry run (scratch schema + read-only prod scan), automatic rebase of waiting changes on native servers, revert CR, single active instance in v1 |
| Build/UI (§10, §12) | Synthetic preview data, `cr_draft` simulation, personal views table/API, export, local→cloud promotion |
| Crates (§3.3) | `keelson-plan` split out; compiler emits neutral `SurfaceModel` |
| Deferred from v1 | Cedar, multi-tenancy, column encryption, audit hash chain, provider branching, MCP toolsets/prompts, WASM compiler build, npx shim, multi-instance rollout |

Open items still marked [VERIFY]: IdP support for Client ID Metadata Documents with Claude/ChatGPT connectors; MCP client tool-count limits; LISTEN behaviour per pooler/provider; WASM compile of `cel` and the compiler crate; final binary size with zen-engine; CEL↔SQL null/decimal semantics.

Mark stored list columns people sort on with `index: true`. Text, email, phone, URL, enum, date, datetime, number and money fields then get both sort directions and a JSON-kind guard index; mixed imported kinds keep the in-memory comparator.
