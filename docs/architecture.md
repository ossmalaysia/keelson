# Keelson technical design

How the current build works. For where the product is heading, see the
[specification](spec.md); this document describes what exists today and says
where it differs.

## Tech stack

| Layer | Choice | Why |
|---|---|---|
| Language | **Rust** (2021 edition), one Cargo workspace | One self-contained program per platform; no runtime to install |
| Storage | **SQLite** through `rusqlite` 0.32 (compiled in, WAL mode) by default; **PostgreSQL** through `postgres` 0.19 with `rustls` when given a connection string | Zero setup with one file to back up; or a managed database when the host has no disk |
| HTTP server | `tiny_http` 0.12 (a patched copy in `vendor/tiny_http`), synchronous, answered by a pool of threads (`KEELSON_WORKERS`, default one per processor up to 8), each with its own database connection | Small and dependency-light; enough for a small team |
| Contract format | YAML (`serde_yaml`), held in memory as `serde_json::Value` | Readable, diff-friendly, easy for AI to edit |
| Passwords | PBKDF2-HMAC-SHA256, 600,000 rounds, per-user salt (`pbkdf2`, `sha2`) | Standard, no native dependency |
| Tokens and keys | 192–256 bits from the OS random source (`getrandom`); only SHA-256 hashes stored | A database leak does not leak credentials |
| Outbound HTTP | `ureq` 2 (used only by `keelson diff` / `propose`) | Blocking client with TLS built in |
| Windows service | `windows-service` 0.7 | Speaks the Service Control Manager protocol |
| Built-in UI | One HTML file, plain JavaScript, no build step, embedded in the program | Nothing to deploy; deliberately limited to grids and forms |
| Packaging | Static musl build on Linux; native builds on macOS and Windows; npm wrapper; install scripts; container image | One download, any distribution |
| Example front-end | Next.js (App Router), TypeScript | Shows the intended way to build rich UI outside Keelson |
| Tests | Rust unit tests; `scripts/smoke.py` end-to-end; real service and installer tests in CI on all platforms | See [Testing](#testing) |

There is no async runtime, no ORM, no web framework and no JavaScript
toolchain in the server.

## Components

```mermaid
flowchart TB
  subgraph Clients
    UI[Built-in UI<br/>grid and forms]
    AI[AI client<br/>Claude via MCP]
    FE[Custom front-end<br/>e.g. Next.js server]
    CLI[keelson CLI<br/>diff / propose]
  end
  subgraph keelson["keelson program (crates/keelson)"]
    HTTP[HTTP loop<br/>main.rs serve]
    AUTH[Identity<br/>users.rs · auth.rs · oauth.rs]
    ROUTE["route()<br/>one place for scopes"]
    MCP[mcp.rs<br/>tools → routes]
    REC[Records<br/>validate · rules · audit]
    CHG[changes.rs<br/>propose · report · approve · rollback]
    OAS[openapi.rs]
  end
  ENG[keelson-engine<br/>computed · invariants · lifecycle · explain]
  EXPR[keelson-expr<br/>parser · evaluator · trace]
  DB[(SQLite<br/>keelson.db)]
  FILE[contract.yaml]

  UI --> HTTP
  AI --> HTTP
  FE --> HTTP
  CLI --> HTTP
  HTTP --> AUTH --> ROUTE
  HTTP --> MCP --> ROUTE
  ROUTE --> REC --> ENG --> EXPR
  ROUTE --> CHG
  ROUTE --> OAS
  REC --> DB
  CHG --> DB
  CHG --> FILE
  AUTH --> DB
```

| Crate / file | Responsibility |
|---|---|
| `crates/keelson-expr` | Expression language: lexer, parser, evaluator over a JSON record, and a step-by-step trace used by Explain. Date functions do their own calendar arithmetic and have no clock: the time and time zone arrive in the bindings under `$clock`, a name no expression can write. No dependencies beyond `serde_json`. |
| `crates/keelson-engine` | Applies a contract's rules to a record: computed fields, invariants, lifecycle transitions and guards, and the explain report. No I/O; core gives it the current time and the workspace time zone once per request (`set_clock`), and bindings carry them to the expressions. |
| `crates/keelson-core` | **Everything that is not tied to a platform.** No web server, no database driver, no threads; it asks its host only for the time and random numbers. Compiles to WebAssembly. |
| `…core/src/lib.rs` | Record CRUD and validation, rollups, `route()`, templates, embedded portal assets. |
| `…core/src/http.rs` | One request in, one response out: sign-in endpoints, OAuth endpoints, health, the portal, and dispatch to `route()` and MCP. Both hosts call this. |
| `…core/src/db.rs` | The `Db` type and the `Backend` trait every database driver implements. The core writes SQLite-flavoured SQL with `?1` placeholders; the few real dialect differences (JSON field access, insertion order) are helper methods. |
| `…core/src/users.rs` | Accounts, password hashing, sessions, login throttle, first-admin setup code. |
| `…core/src/auth.rs` | API keys and the three scopes. |
| `…core/src/access.rs` | Contract roles: record access rules, hidden and read-only fields, per-caller view of the contract, and the who-can-do-what summary. |
| `…core/src/oauth.rs` | OAuth 2.1 authorization server for MCP clients: dynamic client registration, authorization code + PKCE S256, refresh rotation, discovery metadata, consent page. |
| `…core/src/mcp.rs` | MCP JSON-RPC. Each tool maps to a REST route. |
| `…core/src/parts.rs` | Header and lines: `part_of` links, the parent's locks and rules re-checked when a part changes, and `POST /api/v1/batch` (one transaction, rules checked at the end). |
| `…core/src/changes.rs` | Change requests: validation, plain-language diff, data-impact dry run, approval, contract versions, rollback. |
| `…core/src/openapi.rs` | OpenAPI 3.1 generated from the live contract. |
| `…core/src/assets.rs` | The asset library: named, versioned images (logo, stamp) and fonts uploaded by an admin, bytes in the file store. |
| `…core/src/documents.rs` | Documents: resolve a layout from the contract or a template record, filter the data for the viewer and audience, and keep the HTML and PDF on an issue move. Free HTML templates use escaped, fuel-limited MiniJinja with no loader. |
| `…core/src/documents/templates.rs` | Template selection, source validation, previews and provenance. Checks writes and contract changes that can put an invalid source in use. |
| `…core/src/blocks.rs` | Validates layouts and resolves the shared `Doc` for HTML and PDF. It evaluates text and block conditions, filters table lines and builds grouped totals before rendering. |
| `…core/src/pdf.rs` | Measures, wraps and paginates the resolved `Doc`, including running page bands, repeated table headers and options for keeping content together. It uses `ttf-parser`, embedded font subsets and `pdf-writer`. The native host and Worker use the same renderer. Built-in regular, bold and italic faces are in `fonts/`. |
| `…core/src/fill_from.rs` | Resolves create-time text from a linked record, checks data access and expands record placeholders. |
| `crates/keelson` | **The native host.** Command line, socket loop (`tiny_http`), dev mode, stdio MCP, and `backends.rs` with the SQLite and PostgreSQL drivers (TLS modes, reconnects, SQL rewriting for PostgreSQL). |
| `crates/keelson/src/service.rs` | Service mode: systemd, launchd, Windows SCM. |
| `crates/keelson-worker` | **The Cloudflare host.** A Worker fetch handler that forwards to one Durable Object per workspace, and a driver for that object's SQLite storage. |

## Design rules

1. **The contract is the only source of behaviour.** The UI, OpenAPI and MCP
   tool descriptions are all generated from it at request time.
2. **One path for every surface.** REST, the UI and MCP all end in `route()`,
   which checks the caller's scope, then the record path that runs validation,
   engine rules and audit. An MCP tool is a synthetic REST call, so the rules
   cannot differ between surfaces.
3. **AI proposes, a human approves.** Tokens issued to AI clients are capped
   at Builder scope, and approval needs Admin, so there is no call an AI
   client can make that applies a change.
4. **No change deletes data.** Records are stored as JSON documents, so
   removing a field from the contract only stops showing it; the stored value
   stays and reappears if the field is restored.
5. **Fail closed.** No request is served before sign-in; a database error
   during authentication denies access.

## Request flow

A write, for example `PATCH /api/v1/records/Deal/{id}`:

1. **Identify the caller.** A bearer credential (OAuth access token, then API
   key) wins; otherwise the session cookie. In dev mode only, a direct
   loopback request with no credentials acts as a local owner.
2. **Refuse cross-site browsers.** A non-GET request whose `Origin` differs
   from `Host` is rejected.
3. **Scope check** in `route()`, then **access rules** for the entity: a record
   the caller may not read is reported as not found; an action their roles do
   not allow is refused; fields they may not see or set are removed or refused.
   A rule that reads through a link (`account.owner.login == user.name`) gets
   the linked records from `access::Links`, read as stored and never returned;
   a list loads them a link at a time for all its rows.
4. **Field validation**: unknown fields, required, enum values, numeric types,
   defaults; optimistic concurrency if the client sent `version`.
   On create, `fill_from` runs after defaults and before required and record
   rules. It copies text once from a readable linked record after checking
   the condition and every placeholder against destination visibility.
5. **Totals**: rollups over child records are recalculated from the children
   as they are now.
6. **Engine rules**: lifecycle transition and guard, computed fields,
   invariants, then that each `ref` points at an existing record. Rules fail
   closed: one that cannot be evaluated refuses the write. The first violation returns `422` with a code, message and field.
   For a record that is `part_of` another, the parent's lock and invariants
   are checked too, as the parent would be after the write (`parts.rs`).
7. **Store** the JSON document, bump its version, **append to the audit log**
   with actor and surface (`ui`, `api`, `mcp`, `oauth`).

Reads recalculate rollups and computed fields, then project the document down
to the fields the live contract declares.

An automation with `for_each.same` finds peers by comparing stored values
on the triggering record and candidates. It applies the run-as role's read
and field permissions and the loop's `where` before taking the bounded set
of matches. Its actions use the same runner as linked loops.

### Document rendering

The document-level `when` checks the viewer's access to its dependencies
before evaluating the record. On an issue move it evaluates the resulting
record. A preview uses a readable template record selected by the caller.
For an ordinary render, `layout_from` uses the first matching template
in contract sort order, or the contract layout if none match. The caller
and audience determine the data passed to the resolved layout. The
template's source never enters that data.

Record-backed documents use the same layout validation and drawing
pipeline as inline layouts. Saved template previews use draft data and
withhold document-only assets from a template that is outside the current
selection. Kept versions retain their rendered files and template
provenance. A later layout change or a false document condition cannot
change those files. [Document options and preview routes](spec.md#document-layout-options)

## Data model

Everything is in one database: a SQLite file, or a PostgreSQL database. The
tables are the same on both. Tables starting with `_` belong to the engine.

| Table | Holds |
|---|---|
| `<Entity>` (one per entity) | `id`, `data` (JSON document), `version`, `created_at`, `updated_at` |
| `_audit` | entity, record id, action, time, actor, surface |
| `_users`, `_sessions` | accounts with salted password hashes; session token hashes with expiry |
| `_keys` | API key name, scope, SHA-256 hash |
| `_oauth_clients`, `_oauth_codes`, `_oauth_tokens` | registered MCP clients; single-use codes; access and refresh token hashes |
| `_changes` | change requests with their report and status |
| `_contract_versions` | every contract that has been live, in order |
| `_files` | uploaded attachments: who uploaded each and which record field holds it |
| `_assets`, `_asset_versions` | each asset's current version; every version ever uploaded (never deleted) |
| `_documents` | each kept document version: the files holding its HTML (and a layout's PDF), contract and asset versions used, the template record and version when selected, and the data it showed |

Storing records as JSON documents is what makes contract changes cheap and
non-destructive: adding a field needs no migration, and removing one loses
nothing. The cost is no SQL-level typing, indexing or filtering yet; lists are
read whole and filtered in memory.

## Contract changes

```mermaid
sequenceDiagram
  participant P as Proposer (the AI agent, UI, or keelson propose)
  participant K as Keelson
  participant A as Admin
  P->>K: proposed contract + summary
  K->>K: parse, check structure and every expression
  K->>K: diff against live contract, dry-run invariants on existing records
  K->>K: run contract tests
  K-->>P: change request (status: proposed)
  opt Another version goes live while it waits
    K->>K: mark the change as updating in API responses
    K->>K: merge from its base to live, validate, report and run tests again
    K->>K: store the updated proposal, or mark it stale with a reason
  end
  A->>K: approve
  K->>K: check the proposal is pending and based on the live version
  K->>K: create tables, write contract.yaml, record version
  K-->>A: applied — live on the next request
```

A change is classed `additive` or `breaking` (a field or entity removed, or a
type changed). On a native server, an updater merges waiting proposals from
their stored base directly to the latest contract. It merges carried tests by
name, rebuilds the report and runs the tests before saving the new base. The
report records the first base and latest tested version in `rebased`. Failing
tests stay in the report for the owner to review. Conflicts, invalid merges,
missing base versions and changes already present in the live contract become `stale`, with
the reason in `note`. The Worker marks a proposal based on an older version
stale on approval.

An owner can approve a pending change once it is based on the live version.
If the proposal was rebased, the owner reads its new report and the approval
request must include the `base_version` from that response. Rollback re-applies
an earlier contract as a new version and also wakes the updater. Stored records
are kept.

## Identity and access

- **People** sign in with user name and password and get an HttpOnly,
  SameSite=Lax session cookie. Roles map to scopes: Staff = `use`,
  Builder = `build`, Admin = `owner`.
- **First admin.** A new database has no users. The first account created is
  the admin. A request that did not come directly over loopback (for example
  through a tunnel) must also present a setup code the server prints at start
  and writes beside the database.
- **AI clients** use OAuth: they register themselves, the person signs in on
  Keelson's consent page and picks a scope, and the client receives a one-hour
  access token and a rotating 30-day refresh token bound to that person.
  Removing the person invalidates them.
- **Programs** use API keys with a fixed scope and, optionally, contract roles.
- **Data access** is separate from those scopes. The contract may define roles,
  per-entity `access` rules and per-field `read`/`write` lists (`access.rs`).
  Admins and local tools on the server bypass them; everyone else, including
  AI clients acting for a person, is filtered on every read and write. A
  computed field derived from a hidden field is hidden too, and so is one that
  reads a value through a link (`customer.credit_limit`) that the person could
  not read on the linked record, or from an entity they cannot read in full.

## Build flow for developers

`keelson dev` is the same server with two differences: it re-reads
`contract.yaml` whenever the file changes (keeping the last good contract if
the new one is invalid), and it trusts direct loopback requests. A developer
or an AI coding tool edits the contract and a front-end together, tests them,
then `keelson propose` posts the contract to the real server as a change
request. See [the skill](../skills/keelson/SKILL.md).

## Packaging and release

- The Cloudflare Worker is built with `worker-build` and deployed with
  `wrangler`; it is not part of the tagged release.
- A `v<version>` tag builds four programs (Linux x64 static, Windows x64,
  macOS arm64 and x64), attaches each to a GitHub Release as an archive and as
  a raw file with a `.sha256` beside it, and publishes the npm package when
  the `NPM_TOKEN` secret is set.
- `npm/` is a thin launcher: it downloads the raw program for the platform
  from the release matching its version, verifies the checksum, and runs it.
- `install.sh` and `install.ps1` do the same without Node.

## Testing

| Layer | What it covers |
|---|---|
| Rust unit tests | Expression parsing and evaluation, engine rules, contract validation |
| `scripts/smoke.py` | Starts real servers and drives ~115 checks: first admin, sessions, roles, records and rules, MCP, OAuth with PKCE, change approval and rollback, dev mode, `diff`/`propose`, a server claimed from a remote address |
| `scripts/service-test.sh` | Installs, stops, starts and removes a real OS service; run in CI on Linux, macOS (both chips) and Windows |
| `scripts/worker-smoke.py` | 56 HTTP-only checks against the Worker running in Cloudflare's local runtime (`wrangler dev`): first admin, rules, MCP, OAuth, roles, totals, change approval, rollback |
| `scripts/install-test.sh` | Runs the installer and the npm launcher against a local copy of a release, including a tampered download; run in CI on all platforms |

## How this differs from the specification

| Specification | This build |
|---|---|
| Multi-file contract with layers, commands, decision tables, events, automations, views, tests (§4) | Single file: entities, fields, computed, invariants, lifecycle |
| Command execution pipeline, outbox, scheduler (§6) | Direct record writes with rules; no events |
| Storage adapter trait, Postgres and SQLite, typed columns, phased migrations (§7) | One `Db` wrapper over SQLite and PostgreSQL; records are JSON documents in a text column on both, so no migrations are needed and no typed columns exist |
| Policy model: record-level and field-level rules (§8.3) | Contract roles with per-entity access rules (`where` on the record and the caller) and per-field read/write lists, checked in memory; no team or manager relationships, no command-level permissions |
| External identity provider (§8.2) | Built-in accounts and OAuth server |
| Webhooks (§9.3) | Not built |
| Build mode with AI chat, simulation and preview environments (§12) | AI works through an external MCP client; the impact report is the simulation |
| Async server | Synchronous, a pool of request threads; writes are queued one at a time |
| File attachments (not in the specification) | A `file` field type. The native program and container store the bytes in a `files/` folder next to the database; the Cloudflare Worker has no store yet and answers `501 files_not_configured` |
| Single binary, two profiles (local, cloud) | One core with three hosts: native program, container, Cloudflare Worker |

## Known limits

- Requests run on a pool of threads, but only one write runs at a time; the Cloudflare Worker still answers one request at a time.
- With PostgreSQL, each request re-checks the live contract version and uses
  one connection without pooling; fine for a small team, not tuned.
- Lists filter, count and page in SQL when every clause and access rule has an exact translation. Searches (`q`), computed sorts/filters, number-, list- or object-like filter values, unindexed sorts, mixed stored JSON kinds, and access rules outside equality/AND/OR over stored fields and up to three links use the permanent in-memory reference pipeline, narrowed only by safe SQL predicates. Deep offsets still cost the database the rows it skips.
- Search preserves Unicode lowercase matching over every visible value, including ids and timestamps. PostgreSQL search narrowing uses a sequential `ILIKE` over stored JSON; there is no trigram index. Narrowing assumes all data was written by Keelson's compact JSON serializer; direct database writes from other software are outside this guarantee.
- SQLite keeps separate base count and creation-order indexes: `(created_at, updated_at)` covers counts; `(created_at)` preserves rowid ties without a temporary sort. Indexed text/date/datetime/enum/number/money columns get ascending, descending and JSON-kind guard indexes.
- File attachments are stored in a `files/` folder (program, container) or an R2 bucket bound as `FILES` (Cloudflare Worker); a Worker without the binding answers 501. Uploads are capped by `KEELSON_MAX_UPLOAD_MB` (default 10 MB). A file removed from a record, or left unattached after an upload, is kept on disk and is not cleaned up yet.
- List rollups read children in chunks of 100 parents per child entity and link. Rollups over the same children share their worked values.
- Lookups (`customer.credit_limit`, `lookups.rs`) prefetch linked records in chunks and read each record once
  per operation (a read, a write, or a whole list), with its own totals and
  computed values; a linked record's own lookups are worked out three levels
  deep and are null beyond.
- A parent's rules are re-checked when a child changes only through a
  `part_of` link (`parts.rs`), before the child is stored, against a loader
  that sees the pending write; so this holds on the Cloudflare Worker too.
- `POST /api/v1/batch` needs a database that can undo a transaction: the
  Worker's Durable Object SQLite rejects `BEGIN`/`ROLLBACK` as SQL and the
  `worker` crate does not expose `transactionSync`, so batches answer
  `501 batch_not_supported` there.
- PDFs are drawn for layout documents only (a free HTML template is printed by the browser), with no text shaping (scripts that join letters, such as Tamil or Arabic, show unjoined letters). A font asset is read whole for every PDF that uses it, so a large CJK font makes those renders slower. On the Cloudflare Worker, assets named by the resolved layouts of documents a write may keep are prefetched from R2. Other assets and images a document embeds are read into memory on demand (a request that needed them is run again once they are there), and a kept document whose R2 write fails after the move is left without its file.
- No structured logging or metrics; Windows service mode has no log file.

Lists and single-record GETs accept `fields=title,amount` as output projection. Metadata (`id`, `version`, `created_at`, `updated_at`) always remains; unknown or hidden names and an empty selection are errors. Repeated `fields` parameters are unioned. Projection never changes filtering, search, sorting or counts. `fields`, like `labels`, is reserved and cannot filter a same-named field. Labels are built before projection and follow only requested ref fields. Only the requested computed dependency closure is evaluated.
