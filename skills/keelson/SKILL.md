---
name: keelson
description: Build or change an app whose backend is Keelson (a contract-driven backend with REST and MCP). Use when the user wants a backend, data model, business rules or lifecycle for an app, asks to add fields/rules/entities, or wants a front-end (e.g. Next.js) wired to Keelson. Covers the local dev loop, integration, testing, and proposing the tested change to the production server for approval.
---

# Building with Keelson

Keelson is the backend. One file, `contract.yaml`, defines entities, fields,
computed values, invariants and lifecycles. The engine enforces them on every
write and serves REST, MCP and a plain grid/form UI. You do not write backend
code: you edit the contract.

**The rule that shapes everything:** you may change the contract freely on the
local dev server, but you can never apply a change to the real server. There
you only *propose*; a human admin approves in the Keelson UI.

## The loop

1. **Start the dev backend** in the project folder (leave it running in the background):

   ```bash
   keelson dev --template empty
   ```

   Use `--template crm` to start from the CRM. `--template` only applies when
   there is no `contract.yaml` yet; an existing one is never overwritten. This creates `contract.yaml` and
   `keelson-dev.db`, serves `http://localhost:8080`, reloads the contract every
   time the file changes, and needs no sign-in for requests from this machine.
   If `keelson` is not on the PATH, run every command as `npx @ossmalaysia/keelson …`
   (for example `npx @ossmalaysia/keelson dev --template empty`); no install is needed.

   **Extending an app that is already live?** Start from what is really
   running instead of a template, then run `keelson dev`:

   ```bash
   keelson pull --url https://keelson.example.com --key "$KEELSON_PROD_KEY"
   ```

   Read production records through its REST API if you need to see the data,
   but never write to it.

2. **Edit `contract.yaml`** to add what the app needs (format below).

3. **Check it loaded.** After every edit:

   ```bash
   curl -s http://localhost:8080/api/v1/dev/status
   ```

   `contract_ok: false` means the server is still running the last good
   contract; fix the listed `contract_errors` before going on.

4. **Build the front-end against the dev backend.** Read
   `http://localhost:8080/api/v1/openapi.json` for exact schemas, or
   `/api/v1/meta` for the contract as JSON. Call Keelson **from the server
   side only** (Next.js server components, server actions, route handlers):
   Keelson refuses browser requests from other origins, and the API key must
   not reach the browser. Config: `KEELSON_URL` and `KEELSON_API_KEY`
   (no key needed against `keelson dev`). A working client (`lib/keelson.ts`),
   page and server action to copy are at
   https://github.com/ossmalaysia/keelson/tree/main/examples/nextjs

5. **Test the two together**: run the front-end, exercise the real flows, and
   include at least one case the engine should refuse (a skipped lifecycle
   stage, a broken invariant) to confirm the UI shows the engine's message.

6. **Propose the tested contract to the real server.** Ask the user for the
   server URL and a Builder API key (Keelson Settings → API keys) if
   `KEELSON_URL` / `KEELSON_API_KEY` for production are not already set.

   ```bash
   keelson diff --url https://keelson.example.com --key "$KEELSON_PROD_KEY"
   ```

   ```bash
   keelson propose --url https://keelson.example.com --key "$KEELSON_PROD_KEY" --summary "One sentence: what changes and why"
   ```

   `diff` prints the plain-language changes and the impact on production data
   without storing anything. Show that output to the user before proposing.
   After `propose`, tell the user it is waiting for an admin on the Changes
   page. Do not deploy a front-end that depends on the new fields until it is
   approved.

## Contract format

```yaml
keelson: 1
app: { name: procurement, title: Procurement, description: "Suppliers and purchase orders" }
entities:
  Supplier:
    fields:
      name: { type: text, required: true }
      rating: { type: enum, values: [A, B, C], default: B }
      active: { type: bool, default: true }
  PurchaseOrder:
    fields:
      number: { type: text, required: true }
      supplier: { type: ref, entity: Supplier, required: true }
      amount: { type: money, required: true }
      tax_rate: { type: number, default: 8 }
      due: { type: date }
      status: { type: enum, values: [Draft, Approved, Delivered, Cancelled], default: Draft }
      cancel_reason: { type: text }
    computed:
      total: { type: money, expr: "amount * (1 + tax_rate / 100)" }
    invariants:
      - { id: amount_positive, expr: "amount > 0", message: "Amount must be more than zero" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Approved, Delivered, Cancelled]
      terminal: [Delivered, Cancelled]
      transitions:
        - { name: approve, from: [Draft], to: Approved }
        - { name: deliver, from: [Approved], to: Delivered }
        - { name: cancel, from: [Draft, Approved], to: Cancelled, guard: "trim(cancel_reason) != ''", message: "Give a reason before cancelling" }
```

- Field types: `text`, `number`, `money`, `date` (written `YYYY-MM-DD`), `enum` (+ `values`), `ref` (+ `entity`), `bool`.
- Field options: `required`, `default`, `unique: true` (no two records may share the value), `label` (the name used in error messages, e.g. `label: "Quote number"`), `index: true` (add a database index for a field people often filter on).
- Indexes are created from the contract: every `ref`, `unique`, `searchable` and lifecycle field gets one, plus any field with `index: true`. Keelson adds and drops them as the contract changes; never create them by hand.
- Reserved field names: `id`, `version`, `created_at`, `updated_at`.
- A `ref` value must be the id of an existing record of that entity. A record that others refer to cannot be deleted (`409 in_use`).
- A record is created in the lifecycle's `initial` state; later the field may only move along a transition whose `guard` is true. Give a transition a `message`: it is what the person sees when the guard refuses.
- Removing a field or entity hides it; stored data is kept.

### Totals across child records (rollups)

A computed field can total the records that point at this one. Give each line
a `ref` to its parent, then:

```yaml
  Quotation:
    fields:
      number: { type: text, required: true, unique: true }
      status: { type: enum, values: [Draft, Sent, Accepted], default: Draft }
    computed:
      subtotal: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: line_total } }
      line_count: { type: number, rollup: { entity: QuotationLine, via: quotation, op: count } }
      total: { type: money, expr: "round(subtotal * 1.08, 2)" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Sent, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      transitions:
        - { name: send, from: [Draft], to: Sent, guard: "line_count > 0", message: "Add at least one line before sending" }
        - { name: accept, from: [Sent], to: Accepted }
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true }
      quantity: { type: number, required: true }
      unit_price: { type: money, required: true }
    computed:
      line_total: { type: money, expr: "quantity * unit_price" }
```

- `op` is `sum`, `count`, `min`, `max` or `avg`; `via` is the child's `ref`
  field; `field` may be a computed field of the child.
- Rollups are worked out before other computed fields, guards and invariants,
  so all of those can use them. They are always current when a record is read.
- A parent's invariants are checked when the parent is saved, not when a
  child changes.
- **`lock_terminal: true`** makes a record read-only once it reaches a
  terminal state: any edit or delete is refused with `409 record_locked`.
  Without it, `terminal` only stops the lifecycle field from changing.

### Roles: who sees which records and fields

Without a `roles` section, everyone who can sign in sees everything. To
restrict, define roles and give an entity `access` rules:

```yaml
roles:
  sales:   { title: Sales }
  manager: { title: Sales manager, inherits: [sales] }
entities:
  Deal:
    fields:
      title: { type: text, required: true }
      amount: { type: money, required: true }
      owner: { type: user, default: current_user }
      cost: { type: money, read: [manager], write: [manager] }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
    computed:
      margin: { type: money, expr: "amount - cost" }
```

- **An entity with `access` is closed by default.** A person may act only if
  one of their roles has a rule allowing the action (`read`, `create`,
  `update`, `delete`, or `all`) whose `where` is true for the record. An
  entity without `access` stays open to everyone who can sign in.
- **`where`** sees the record's fields plus `user.name` and `user.roles`.
  On an update it must hold before and after the change, so "own records
  only" also stops handing a record to someone else.
- **`type: user`** holds an account's user name; `default: current_user` fills
  in whoever creates the record.
- **Field `read` / `write`** list the roles allowed. A field a person cannot
  read is left out of every response, of `/meta` and of the OpenAPI
  description, and so is any computed field worked out from it.
- **Admins see and do everything.** An admin assigns roles to people in
  Settings → People, and to API keys when creating them. A front-end's API key
  needs the roles for whatever it must read.
- A record a person may not read answers `404`, as if it did not exist; an
  action their role does not allow answers `403 not_allowed`.
- `/meta` gives each entity a `can: { create, update, delete }` for the caller:
  use it to decide which buttons to show.
- `GET /api/v1/access` (Builder) summarises who can do what, role by role.
  Read it before proposing a change to access rules, and tell the admin what
  each role gains or loses.

### Expressions

Field names, numbers, strings in single quotes, `null`, `+ - * / %`,
`== != < <= > >=`, `&& || !`, `in [..]`, and these functions only:
`abs round min max len coalesce trim lower upper starts_with contains`.
A misspelt field or an unknown function is rejected when the contract loads.

- **A text field with no value reads as `''`**, so `note != ''` works on
  optional text. Use `trim(note) != ''` to refuse spaces-only text.
- **Any other field with no value reads as `null`.** Arithmetic and `< <= > >=`
  on `null` give `null`. An invariant that comes out `null` passes (the value
  is not filled in yet); one that comes out `false` fails. To make a value
  compulsory, mark the field `required`.
- **A guard must come out exactly `true`.**
- "X needs Y" is written `status != 'Done' || trim(note) != ''`. Put it in an
  invariant if it must stay true on later edits, and in a guard as well if you
  want a specific message for that move.

## REST API

| Call | Purpose |
|---|---|
| `GET /api/v1/records/{Entity}` | list → `{ items: [...] }`. Filter with `?field=value` (exact match, repeatable), sort with `?sort=field` or `?sort=-field`, page with `?limit=N&offset=M`: when more records follow, the reply has `next_offset`. With no `limit` a list returns every record, so page long lists |
| `POST /api/v1/records/{Entity}` | create |
| `GET / PATCH / DELETE /api/v1/records/{Entity}/{id}` | read, partial update, delete |
| `GET /api/v1/explain/{Entity}/{id}` | computed values and rules with their evaluation trace |
| `GET /api/v1/meta`, `GET /api/v1/openapi.json` | the contract as JSON; OpenAPI 3.1 |

Errors are `{ "error": { "code", "message", "field" } }` with 4xx status.
Codes worth handling: `transition_not_allowed`, `guard_failed`,
`invariant_failed`, `invalid_reference`, `not_unique`, `record_locked`,
`in_use`, `unknown_field`, `conflict` (send the record's `version`
on PATCH to detect concurrent edits). Timestamps are ISO 8601 UTC strings. Show `message` to the user; never
re-implement the rule in the front-end. Read stages and allowed moves from
`/api/v1/meta` instead of hard-coding them.

## Apps where people sign in

An API key acts as a key, not a person: roles and `where: owner == user.name`
rules cannot apply, and a field with `default: current_user` refuses writes made
with it. When each person should see only what their role allows, sign them in
on Keelson instead (OAuth 2.1 with PKCE, the same way AI clients connect):

1. Register the app once: `POST /oauth/register` with
   `{"client_name": "...", "redirect_uris": ["https://app.example.com/auth/callback", "http://localhost:3000/auth/callback"]}`.
   Keep the returned `client_id` as config (`KEELSON_CLIENT_ID`); there is no secret.
2. Sign-in route: make a PKCE verifier and `state`, keep both in httpOnly cookies,
   redirect to `/oauth/authorize?response_type=code&client_id=...&redirect_uri=...&state=...&code_challenge=...&code_challenge_method=S256`.
   The person signs in on Keelson's page; the app never sees the password.
3. Callback route: check `state`, then `POST /oauth/token` (form-encoded:
   `grant_type=authorization_code`, `code`, `code_verifier`, `redirect_uri`,
   `client_id`). Store `access_token` (1 hour) and `refresh_token` (30 days)
   in httpOnly cookies; refresh with `grant_type=refresh_token`.
4. Call the REST API from the server with `Authorization: Bearer <access_token>`.
   `GET /api/v1/whoami` gives the person's name and roles. On a 401, clear the
   cookies and sign in again.

`examples/sales-demo` in the Keelson repository does exactly this in Next.js
(`lib/session.ts` and `app/auth/*`).

## Not possible yet (say so rather than work around silently)

- Locking the child records of a locked parent (lines of an accepted
  quotation can still be edited unless the line has its own rule).
- Rules that depend on a team or reporting line ("my team's records"); only
  the person's own name and roles are available in `where`.
- File attachments.

## Do not

- Do not run `keelson dev` against real data or expose it through a tunnel.
- Do not put the API key in client-side code or `NEXT_PUBLIC_*` variables.
- Do not edit the production `contract.yaml` or database directly.
- Do not try to approve your own proposal: the server refuses it by design.
