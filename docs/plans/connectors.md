# Plan: connectors (an entity filled from an outside source), mail first

Status: built (all three steps, 2026-12-03). The owner said build on 2026-12-03. It replaces the mail-only design on branch `mail-sync` (a `mail:` contract section and a `_mail` table), which the owner asked to make generic. Build in three steps (section 7).

## 1. Why

A business's conversations with customers happen in a mailbox. The app should hold each mail as a record, without anyone copying it by hand. The same need returns for calendars, chat and payments, so the core gets one generic building block: an entity that an outside source fills. Mail from Microsoft 365 is the first connector.

Filing a mail on the right customer is not part of this plan. It is done by ordinary automations on the entity (`when: { entity: Mail, created: true }`) and by people or an external AI agent through the normal record tools. The automation language additions it needs (`find`, a step-level `if`, `as:` on create, text helpers) are a separate plan.

## 2. Goals, non-goals

Goals:
- **A contract declares the source.** An entity has `source: { connector: <name>, ... }`, and fields take a value from the connector with `from: <fact>`. Everything else about the entity (labels, lists, access, other fields, automations) is ordinary.
- **Connector fields are read-only.** No person, key, import or automation can write a `from:` field, create a record of a connector entity, or delete one. Only the connector does. Other fields on the entity are written under the normal access rules.
- **Each outside item becomes one record, once.** Idempotent by the provider's id, per entity. A later change at the source updates the `from:` fields only. An item removed at the source is kept and flagged, never deleted.
- **Records go through the normal write path**, as the app itself: validation, unique keys, refs, automations and the audit log all apply. The audit shows surface `connector`.
- **Microsoft 365 mail connector** (`microsoft365.mail`): one mailbox, app-only Graph access, Inbox and Sent Items, every 2 minutes, with attachments.
- **Private settings on the machine**, never in the contract: `data/connectors/<Entity>.json`, mode 0600, as remote access and backups do.
- **The same everywhere:** Settings → Connectors in the UI, REST, MCP and CLI.
- **Status and alerts:** last sync, counts, last error. A sync failing for 15 minutes notifies admins, and so does its recovery.
- **A start date** bounds the first sync. No sync runs until one is set.

Non-goals (this round):
- Filing rules (the automation additions above).
- Sending mail, real-time push (Graph webhooks), calendar, Gmail, IMAP.
- A "bring your own" connector that pushes records through the API.
- More than one mailbox per entity.
- Moving mail an app already holds in another entity into the new one. That touches live data and needs a backup and the owner's go-ahead (section 8).

Anti-goals:
- A mail lost, half-saved or duplicated.
- A secret in a log, a response, the contract or git.
- A sync that overwrites what a person or an automation wrote (`customer`, `contact`).
- Real mail in the repository. Tests use made-up messages only.

## 3. Constraints

- One binary. Existing dependencies only (`ureq`, `rustls`, `ring`, `sha2`). Graph is plain HTTPS and JSON.
- The sync loop runs only in `keelson serve` on one native server. The Cloudflare Worker build and a multi-server PostgreSQL deployment do not sync; the contract still validates there, and the status says why.
- The core stays generic: nothing in the framework knows about mail. The connector is one module behind a small trait.

## 4. Decisions taken as defaults (the owner can change any of them)

1. Unfiled mail (no customer) is visible to admins and the AI agent's role. This is the app contract's access rule, not engine code.
2. A mail's body is visible to everyone who can see its customer.
3. New senders are held (left unfiled) at first; creating leads automatically comes with the filing plan.
4. Mail an app already holds elsewhere moves to the Mail entity later, and only with the owner's go-ahead.
5. Sync is for a single native server only.
6. Mail deleted in the mailbox is kept and flagged.

## 5. Design

**Contract.**

```yaml
Mail:
  source: { connector: microsoft365.mail, folders: [inbox, sent] }
  fields:
    subject:    { type: text, from: subject }
    body:       { type: text, from: text }
    sender:     { type: email, from: from }
    sender_name:{ type: text, from: from_name }
    to:         { type: text, from: to }
    cc:         { type: text, from: cc }
    at:         { type: datetime, from: at }
    direction:  { type: enum, values: [IN, OUT], from: direction }
    thread:     { type: text, from: thread }
    message_id: { type: text, from: internet_message_id }
    files:      { type: file, multiple: true, from: attachments }
    removed:    { type: bool, from: removed }
    customer:   { type: ref, entity: Customer }   # ordinary: filled by rules, people or an agent
    contact:    { type: ref, entity: Contact }
```

Contract checks:
- `source.connector` names a connector the build knows; its options are checked by that connector.
- `from:` names a fact of that connector, on a field whose type the fact fits (the connector declares each fact's type; an enum fact declares its values, and the field's values must include them).
- `from:` is refused on an entity without `source`, and on a `required` field that the connector cannot always fill.
- A connector entity cannot be numbered, be a part of another entity, or have a lifecycle that locks `from:` fields.

**Framework (core).**
- A trait for a connector: its name, its facts and their types, a check of its contract options, and "give me the next batch of changes since this saved position". A change is: upsert an item (provider id plus facts), or mark an item removed.
- Two system tables:
  - items: entity, provider id (unique per entity), record id, removed flag, first and last seen
  - state: entity, key, value (a connector's saved position, such as a delta link)
- Applying a batch, one transaction per item:
  - a new provider id creates the record
  - a known one updates only the `from:` fields whose value changed, and writes nothing when none did
  - a removal sets the `removed` fact, if mapped, and the flag in the items table
- The saved position is written only after every item of the batch is committed. A crash repeats the batch, and the provider id makes that harmless.
- A failure on one item (for example a validation error) never stops the batch. The item is recorded as failed with its error, shown in the status, and retried on the next change of that item or by "sync now".
- Writes are made by the app itself (actor `connector:<name>`, surface `connector`) through the normal write path. The read-only rule on `from:` fields and on create and delete is enforced in that same path, so it covers REST, MCP, the UI, import and automations.
- `keelson connector ingest <Entity> <file.json>`: applies a file of changes. It is for tests and for imports from another system.

**Microsoft 365 mail connector.**
- Options in the contract: `folders` (any of `inbox`, `sent`; default both).
- Private settings: tenant id, client id, client secret, mailbox address, start date, interval (default 2 minutes), enabled.
- Token: client credentials (`https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token`, scope `https://graph.microsoft.com/.default`), cached until shortly before it expires.
- Folders: `/users/{mailbox}/mailFolders/inbox/messages/delta` and `sentitems`, with `$select` of the needed properties, a `receivedDateTime ge <start>` filter, and the headers `Prefer: IdType="ImmutableId"` and `Prefer: outlook.body-content-type="text"`. The immutable id is the provider id, so a mail moved between folders stays one record.
- One saved delta link per folder. Paging follows `@odata.nextLink`; each page is one batch.
- Facts: `subject`, `text` (plain body, cut at 64 KB), `preview`, `from`, `from_name`, `to`, `cc` (addresses, comma separated), `at` (received time for Inbox, sent time for Sent Items), `direction` (`IN`, `OUT`, by folder), `thread` (conversation id), `internet_message_id`, `attachments` (files), `attachment_names`, `has_attachments`, `auto_reply` and `list_mail` (from the `Auto-Submitted`, `X-Auto-Response-Suppress` and `List-Id` headers), `web_link`, `removed`.
- Attachments come from `/messages/{id}/attachments`. File attachments up to 25 MB each are kept through the file store; inline images and larger files are named in `attachment_names` only.
- Throttling: honour 429 and 503 with `Retry-After`, then back off.
- "Check connection" gets a token and reads one message.
- An `@removed` entry in a delta page marks the item removed.

**Surfaces.**
- Settings → Connectors: one card per connector entity, with the connection form, a setup guide, start date, "Check connection", "Sync now", and status (last sync, records made and updated, failed items with their error, last error).
- REST: `GET /api/v1/connectors`, `PUT /api/v1/connectors/<Entity>/settings`, `POST .../check`, `POST .../sync`.
- MCP: `connector_status`, `connector_sync_now`.
- CLI: `keelson connector status | sync | ingest`.
- Changing settings needs the owner scope. Reading status needs build scope or owner. Secrets are never returned after they are saved.
- Setup guide (UI and `docs/connectors.md`):
  1. Register an app in Microsoft Entra.
  2. Add the application permission `Mail.Read` and grant admin consent.
  3. Limit it to the one mailbox (RBAC for Applications, or `New-ApplicationAccessPolicy`).
  4. Create a client secret and paste the tenant id, client id, secret and mailbox address.

## 6. Approaches considered

- **A mail-only contract section with its own matching language (the first design), or a generic connector plus ordinary automations:** the generic one. Matching rules belong to the app, and the next source (calendar, chat) reuses the framework.
- **Mail copied into the app's Activity entity, or its own entity:** its own entity. The connector then owns its records fully, and the read-only rule is simple.
- **Graph's default ids or immutable ids:** immutable. Default ids change when a mail moves folder, which would duplicate the record.
- **Delegated sign-in or app-only:** app-only. A shared mailbox on a server must not stop when a person's sign-in expires.

## 7. Build steps (one at a time, each with tests, each reviewed before the next)

1. **Framework, no provider.**
   - contract checks for `source` and `from:`
   - the two system tables
   - applying changes (create, update, remove, failed item)
   - the read-only rule on every surface
   - `keelson connector ingest`, with a test connector that declares a few facts
   - Tests: create once and replay; update changes only `from:` fields and leaves `customer` alone; no write when nothing changed; removal flags and keeps; a failing item does not stop the batch and is retried; a write to a `from:` field, a create and a delete are refused on REST, MCP, import and from an automation; an automation fires on a created record; the audit row; each contract check.
2. **Microsoft 365 mail connector.**
   - token, delta per folder, paging, saved links, facts, attachments and their cap, throttling, `@removed`, "check connection"
   - Tests against an in-process HTTP stub, with made-up messages. No network.
3. **Server and surfaces.**
   - the sync loop in `keelson serve`, one run at a time, not before a start date is set
   - settings files, status, alerts (once on failure, once on recovery)
   - REST, MCP, CLI, the Settings page, `docs/connectors.md`, the build skill section
   - Tests: scope checks, secrets never returned, alerts, no sync without a start date.

## 8. After the build (owner's steps)

- Register the Entra app (the four steps above) and paste the values in Settings → Connectors.
- Set the start date to the old system's last import, so no mail arrives twice.
- Later, with a backup and the owner's go-ahead: move mail already held in another entity to Mail. The stored ids are Graph's default ids, so the move translates them to immutable ids (`translateExchangeIds`) or matches on the internet message id.

## 9. Left to the builder

Module layout, table and column names, UI copy, page sizes, the exact text trimming, and the trait's exact shape.

## 10. Sign-in without a secret (decided 2026-12-04)

The owner decided that businesses running Keelson may not host it well, so connecting a mailbox
must need no secret and no app registration from them.

- **Default: Microsoft's device sign-in** (OAuth 2.0 device authorization grant, a public client).
  The server asks for a code, the person types it at `https://microsoft.com/devicelogin` and signs
  in; the server polls and keeps the refresh token in `connectors/<Entity>.token.json` (0600),
  rotated on every refresh and saved before the new access token is used. No redirect address, so
  it works on any host. Delegated scopes: `offline_access openid profile User.Read
  Mail.Read.Shared` (none needs admin consent).
- **Group mailboxes** need `GroupMember.Read.All` and `Group-Conversation.Read.All` (admin consent):
  asked for only by a second, administrator's sign-in when a chosen mailbox is a group. Group mail
  is read conversations → threads → posts, by an inclusive watermark (no delta exists).
- **Choosing after signing in**: the account's own mailbox, its Microsoft 365 groups, or a typed
  address (Graph cannot list shared mailboxes). Several mailboxes per entity; each checked (readable,
  kind) before it is saved; a `mailbox` fact says where a mail was read.
- **The app registration route stays**, as an advanced option; settings saved before `auth`
  existed are `auth: app`.
- **The client id** of the shared "Keelson" app is a built-in constant, empty until the app is
  registered; an operator may set their own (`signin_client_id`). Without either, the page says
  what is missing.
- **Costs accepted**: a public client's sign-in stops on a password change or reset, after 90 days
  unused, or on revocation (the sync says "reconnect: sign in again" and alerts); a tenant can
  block device sign-in with Conditional Access (then the app route is the way).

