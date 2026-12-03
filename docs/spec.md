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
| `money` | `rust_decimal`; currency fixed per field in v1 (no currency column) | `numeric(19,4)` | `INTEGER` scaled by 10^4 |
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

- **`pii`** = personal data about an individual (PDPA): masked for roles without explicit access, never stored in audit values, masked in AI context, subject to retention and data-subject export/delete.
- **`sensitive`** = business-confidential, not personal (cost, margin): hidden from roles without access and excluded from AI context at `masked_sample` level, but not subject to PDPA workflows.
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
- **Actions** (`do`, in order): `update: { set }` on the record, `update: { record: <part_of ref>, set }` on its parent, `move: <name>` (optional sibling `record: <part_of ref>`), `create: { entity, data }`. Every value is an expression (§5) worked out on the record that fired, lookups included.
- **Who acts.** `run_as` (required) names a declared role. The actor is `automation:<name>` holding only that role: no account, not an admin. Validation refuses an automation that writes a `type: user` field, creates a record with `default: current_user`, or makes a move whose `set` uses `current_user`.
- **Through the kernel.** Each action is an internal request through `route`/`handle`: defaults, blocked writes, read checks, field and entity access, guards, `roles:` on moves, invariants, `part_of`, numbering, document freezes and locks all apply. A refused action fails the run; it is never forced (C4).
- **Checks when proposed**: unknown entity/field/move/state, expressions that do not parse, `run_as` not declared, `record:` not a `part_of` field, the `current_user` cases, and a value copied to a field some of whose readers could not read it at its source (`access::copy_leak`, the same rule as `lookup_leak`). Change review lists each automation added, changed or removed, and flags a new or changed `run_as` as an access change.
- Runtime: §6.4 (queue), §6.5 (runner). Not in version 1: webhooks, email, calls to other systems, `deleted` triggers, writing to a record other than the one that fired, its `part_of` parent or a new one.

### 4.12 Views

```yaml
views:
  pipeline_by_stage:
    on: Deal
    where: "!(stage in ['won','lost'])"
    group_by: [stage]
    aggregate: { count: "count()", total: "sum(amount)", weighted: "sum(weighted_value)" }
  my_overdue_tasks:
    on: Task
    where: "owner == principal.user_id && due_date < today && status != 'done'"
    sort: [due_date]
```

Views are named, parameterisable read queries. `where` MUST be in the SQL-translatable subset. Exposed as REST endpoints and MCP tools. Row and field policies are always applied on top.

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

### 5.2 Bindings

| Name | Available in |
|---|---|
| fields of the current record (bare names), `self` | computed, invariants, guards, preconditions, effects |
| `input` | commands |
| `principal` (`user_id`, `roles`, `team_ids`, `managed_team_member_ids`) | everywhere except stored computed |
| `now`, `today` | everywhere except stored computed; fixed once per request |
| `event`, `item` | automations |
| ref traversal `company.tier` | one hop in v1 (planner preloads) |

### 5.3 Function library v1

`date(x)`, `days_between(a,b)`, `days_since(x)`, `add_days(d,n)`, `round(x,n)`, `min`, `max`, `abs`, `coalesce`, `contains`, `starts_with`, `lower`, `upper`, `len`, `money(amount,'MYR')`, `decide(name, map)`, `count()/sum()/avg()/min()/max()` (views only), `start_of_month(d)`, `end_of_month(d)`, `start_of_week(d)`. Cross-record values such as `last_activity_at` are **rollups** (§4.5.1), not expressions.

Implemented so far (see skills/keelson/SKILL.md, "Expressions"): `if(c,a,b)` (lazy), `today()`, `now()`, `days_between(a,b)`, `hours_between(a,b)`, `add_days(d,n)`, `add_hours(dt,n)` and `date(value, format)`, which formats rather than converts. `today()` uses `app.timezone`, a fixed UTC offset; time zone names are not supported yet.

Money arithmetic uses decimal semantics; mixing currencies is a type error.

### 5.4 SQL-translatable subset

For `where` in views, policies' row filters, filterable computed fields and DB `CHECK` constraints, only: field refs (incl. one-hop refs → JOIN), literals, `principal.*`, `now/today`, comparison, `&& || !`, `in`, `contains` (lists), `starts_with`, `== null`, arithmetic on numerics/dates. The compiler translates to `sea-query` expressions and rejects anything outside the subset with a clear error. **[VERIFY]** exact type mapping of CEL null/decimal semantics to SQL three-valued logic; spike required.

### 5.5 Limits

Max expression length 4 KB; evaluation cost budget per expression; no recursion (CEL has none). `decide()` depth 1 (decisions cannot call decisions in v1).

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
- **Admin**: `GET /api/v1/automations`, `GET /api/v1/automations/runs?status=` (build scope; error text to admins only), `POST /api/v1/automations/runs/{id}/retry` and `PUT /api/v1/automations/{name}/paused` (owner), and the same as MCP tools.
- **Date rows**: a date trigger is a future queue row, keyed `(automation, record, date value)`, armed when the record is created or its date changes (the row for the old date is replaced; no date, no row) and deleted with the record. `_automation_settings` keeps, per date automation or schedule, a fingerprint of the definition and `armed_from`: on every contract load (`clock::sync`) one that is new or changed is armed from that moment, so nothing fires for history, and a backfill pass pages through existing records by id (300 a tick, no long transaction) arming those still to come.
- **Schedules**: `last_slot` per automation. When the latest slot (in `app.timezone`, a fixed offset) is newer, one pass over `for` (paged by id, 300 a tick, a cursor kept between ticks) queues a run per matching record keyed `(automation, slot, record)`. After downtime or a pause it catches up once, with the latest slot; a new or changed schedule starts at its next slot. Date and schedule runs start their own chain, `fired_by: clock`.
- **Re-arming**: the arming fingerprint is the definition plus `app.timezone`, so a changed zone recomputes due times; an automation that leaves the contract forgets its arming, so a rollback or re-add arms again from then, with a backfill. Queue rows are indexed by `(entity, record_id, automation)` so arming and deleting a record's rows stay cheap however long the queue.
- **Bursts**: runs the clock fires (dates, slots) start at most 100 a minute per automation; the rest wait a minute. A paused date automation's rows each run once on resume, `if` checked then. The clock's own work (backfill, slot passes) counts inside the runner's slice budget.
- **Waking**: `next_due` is the earliest queued run, the next slot of each schedule that is not paused, or now while a pass is under way; the Worker's alarm is set to it, the native runner thread checks every 30 s, `keelson dev` every 30 s when idle.

### 6.5.1 Housekeeping

Retention jobs prune `keelson_outbox` (dispatched > 7 days), `keelson_idempotency` (> 24 h), `keelson_jobs` (completed > 30 days), expired preview environments, and soft-deleted records past `retention.soft_deleted`. All configurable.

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
| `GET /meta/contract` | effective contract (filtered by principal) |
| `GET /meta/ui` | UI metadata for renderer |
| `GET /openapi.json` | OpenAPI 3.1, regenerated per version |
| `/changes/*` | CR endpoints (build scopes) |
| `/approvals/*` | pending operations + CR approvals |

Filtering syntax: `?filter=` with the SQL-translatable CEL subset (validated, parameterised; never string-concatenated). Pagination: opaque cursor on `(sort keys, id)`. Response header `Keelson-Contract-Hash`.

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
- **Tool generation (use level):** one tool per command (`close_deal`), per view (`view_pipeline_by_stage`), plus generic `search_<entity>`, `get_<entity>`, `explain_value`, `explain_access`, `describe_entity`. Input schemas are JSON Schema from the contract; descriptions come from `description`/`why`.
- **Tool list varies by authorisation, never by connection:** the list is computed from (token scopes ∩ user policies ∩ client allowlist keyed on the token's `client_id`) and the active bundle. `cacheScope` is per-principal; `ttlMs` short (default 60 s) so swaps propagate even to clients not listening.
- **Tool annotations:** reads `readOnlyHint: true`; delete or `confirm: true` commands `destructiveHint: true`; `idempotent: true` → `idempotentHint: true`; all `openWorldHint: false`. Annotations are hints for clients; the server never relies on them for safety.
- **Tool budget:** v1 uses the per-client tool allowlist (§8.7) and MUST keep generic tools available so clients with tool limits still work; selectable toolsets in v1.1. **[VERIFY]** practical tool-count limits in major clients.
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

`draft → validating → (invalid | awaiting_approval) → approved → deploying(expand → swap → backfill) → live → (contract_pending → contracted) | rolled_back | rejected | superseded`

- A CR is based on `base_hash`. If the environment moved on before approval, the CR is marked `superseded`; Build mode can re-propose it against the new base in one step (v1 has no automatic rebase).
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
| Change mgmt (§11) | Class table fixed (policy changes = logic), self-approval rules, simple dry run (scratch schema + read-only prod scan), no auto-rebase, revert CR, single active instance in v1 |
| Build/UI (§10, §12) | Synthetic preview data, `cr_draft` simulation, personal views table/API, export, local→cloud promotion |
| Crates (§3.3) | `keelson-plan` split out; compiler emits neutral `SurfaceModel` |
| Deferred from v1 | Cedar, multi-tenancy, column encryption, audit hash chain, provider branching, auto-rebase, MCP toolsets/prompts, WASM compiler build, npx shim, multi-instance rollout |

Open items still marked [VERIFY]: IdP support for Client ID Metadata Documents with Claude/ChatGPT connectors; MCP client tool-count limits; LISTEN behaviour per pooler/provider; WASM compile of `cel` and the compiler crate; final binary size with zen-engine; CEL↔SQL null/decimal semantics.

Mark stored list columns people sort on with `index: true`. Text, email, phone, URL, enum, date, datetime, number and money fields then get both sort directions and a JSON-kind guard index; mixed imported kinds keep the in-memory comparator.
