# Connectors: an entity filled from an outside source

A connector entity is an ordinary entity whose records are made by something outside the app. The
first connector reads a Microsoft 365 mailbox, so each mail becomes one record, without anyone
copying it. Everything else about the entity (labels, lists, access rules, your own fields,
automations) works as for any entity. The design is in
[plans/connectors.md](plans/connectors.md).

Filing a mail on the right customer is not done by the connector. Do it with automations on the
entity (`when: { entity: Mail, created: true }`), or by people, or by an AI client through the
normal record tools.

## In the contract

```yaml
Mail:
  title: Mail
  label: subject
  source: { connector: microsoft365.mail, folders: [inbox, sent] }
  fields:
    subject:     { type: text,  from: subject }
    body:        { type: text,  from: text }
    sender:      { type: email, from: from }
    sender_name: { type: text,  from: from_name }
    to:          { type: text,  from: to }
    cc:          { type: text,  from: cc }
    at:          { type: datetime, from: at }
    direction:   { type: enum, values: [IN, OUT], from: direction }
    thread:      { type: text,  from: thread }
    message_id:  { type: text,  from: internet_message_id }
    files:       { type: file, multiple: true, from: attachments }
    removed:     { type: bool,  from: removed }
    customer:    { type: ref, entity: Customer }   # ordinary: filled by rules, people or an agent
    contact:     { type: ref, entity: Contact }
```

`source.connector` names a connector this build knows. `folders` is any of `inbox` and `sent`
(default both). A field takes its value from the connector with `from: <fact>`. `keelson validate`
checks that the fact exists, that the field's type fits it, and (for an enum fact) that the field's
values include the fact's. It refuses `from:` on an entity without `source:` or `send:`, on a `required` field
that the connector cannot always fill, and a connector entity that is numbered, is a part of another
entity, or has a lifecycle that locks a `from:` field. An automation cannot create a connector
entity's record or set a `from:` field.

### The facts of `microsoft365.mail`

| Fact | Field type | What it holds |
| --- | --- | --- |
| `subject` | text | The subject |
| `text` | text | The body as plain text, cut at 64 KB |
| `preview` | text | Microsoft's short preview of the body |
| `from` | email | The sender's address |
| `from_name` | text | The sender's name |
| `to` | text | Recipient addresses, comma separated |
| `cc` | text | Cc addresses, comma separated |
| `at` | datetime | When it was received (Inbox) or sent (Sent Items). Always set |
| `direction` | enum `IN`, `OUT` | By folder: Inbox is `IN`, Sent Items is `OUT`. Always set |
| `thread` | text | The conversation id |
| `internet_message_id` | text | The standard `Message-ID` header |
| `keelson_send` | text | The send attempt tag of a tagged copy in Sent Items |
| `attachments` | file, multiple | File attachments up to 25 MB each, kept in the file store |
| `attachment_names` | text | Names of every attachment, including the ones not kept |
| `has_attachments` | bool | Always set |
| `auto_reply` | bool | From the `Auto-Submitted` and `X-Auto-Response-Suppress` headers. Always set |
| `list_mail` | bool | From the `List-Id` header (a mailing list). Always set |
| `web_link` | url | A link to the mail in Outlook on the web |
| `mailbox` | email | The address of the mailbox it was read from. Always set |
| `removed` | bool | Set when the mail was removed at the source. Always set |

"Always set" facts can be used on a `required` field; the others cannot.

## Read-only rule

A connector's records are made and changed by the connector alone.

- Nobody can create or delete a record of a connector entity, from the screens, REST, MCP, an
  import or an automation. The record screens show no New or Delete.
- Nobody can write a `from:` field. The screens show these fields as read-only.
- Other fields (`customer`, `contact` and anything you add) are written under the normal access
  rules, and a sync never overwrites them.
- A mail removed in the mailbox is kept and flagged (`removed`), never deleted.

Each outside item becomes one record, once: the provider's id is unique per entity. A later change
at the source updates only the `from:` fields whose value changed. Writes are made by the app
itself (actor `connector:<name>`, surface `connector`) through the normal write path, so
validation, unique keys, refs, automations and the audit log all apply. A failure on one item (a
validation error, say) never stops the others: it is listed under failed items and tried again
when that item changes at the source, or on **Sync now**.

## Connect Microsoft 365: sign in

What the business needs: **nothing but an account that can open the mailbox.** No app
registration, no secret, no PowerShell.

1. Open **Settings > Connectors** (Account menu, owner) and press **Connect**.
2. The page shows a short code and Microsoft's address (`https://microsoft.com/devicelogin`). Open
   the address on any device, type the code, and sign in as the account that can open the mailbox.
   Approve what the app asks for (it reads mail the account can open, and its own profile). The page
   updates by itself; a reload keeps showing the same code until it expires (15 minutes).
3. **Choose the mailboxes** to read. The list offers the account's own mailbox and the Microsoft 365
   groups it belongs to. A shared mailbox cannot be listed by Microsoft: type its address under
   **Another mailbox** and press **Check**. Each mailbox is checked before it is saved: that it can
   be read, and its kind (a user or shared mailbox, or a group). One sign-in can read several.
4. Set the **start date**: nothing older is ever read, and no sync runs until one is set. Set it to
   the date your old system last imported mail, so no mail arrives twice. Switch **Enabled** on and
   save. **Check connection** reads one message of each mailbox; **Sync now** starts a run at once.

This is Microsoft's device sign-in (the OAuth 2.0 device authorization grant): the server never
sees a password and holds no secret of its own. Microsoft gives it a refresh token, which it renews
on every use and keeps in a private file. Reading is delegated: it reaches only what the signed-in
account can open in Outlook. Connect with a service or shared-mailbox account rather than a person's:
a sign-in lasts only as long as the account behind it.

### A group mailbox

A Microsoft 365 group's mail lives in its conversations, not in a mailbox folder. Reading it needs
two permissions that an administrator must approve (`GroupMember.Read.All` and
`Group-Conversation.Read.All`), so ordinary sign-ins never ask for them. When a chosen mailbox is a
group, the page says an administrator must sign in once, and offers **Sign in as an administrator**: a
Microsoft 365 administrator signs in the same way, and approves group access for the organisation.

A group post gives fewer facts than a mail: no own subject (the thread's topic is used), no
`internet_message_id`, no headers (so `auto_reply` and `list_mail` are always false), no `web_link`,
and the thread's recipients rather than the post's. It is always `IN`. There is no change feed for
group conversations: the connector keeps a watermark (the newest post taken), reads the oldest new
posts first, at most 25 per page, and cannot tell a deleted post (it stays as it is).

### When the sign-in stops working

Microsoft stops accepting the saved sign-in when the account's password is changed or reset, when
it has not been used for 90 days, when an administrator revokes it, or when a Conditional Access
policy requires it. A reading connector stops syncing and tells admins at once. Press **Connect
again** under Settings > Connectors.

On SQLite, a send-only connector with a saved Microsoft sign-in refreshes its token at startup
and every hour, even when the send queue is empty. A network error, throttling, server error or
failure to save the refresh is checked again after five minutes. If Microsoft refuses the saved
sign-in, the connector shows **Sign in again** and tells admins once, with the account and the
reason when known. The hourly checks continue. A successful check or a new sign-in can restore
sending and resume eligible approved emails.

A tenant can block device sign-in with Conditional Access ("authentication flows"). Then sign-in
cannot be used there: connect with an app registration instead (below).

### Advanced: connect with an app registration

For a business that prefers its own app registration with a secret (app-only access, which keeps
working whatever happens to a person's account):

1. Register an app in Microsoft Entra (Entra admin center, App registrations, New registration;
   a single-tenant app).
2. Add the application permission `Mail.Read` (API permissions, Add a permission, Microsoft Graph,
   Application permissions) and choose Grant admin consent.
3. Limit it to the one mailbox. `Mail.Read` alone reaches every mailbox in the company. Use RBAC for
   Applications in Exchange Online, or in older tenants `New-ApplicationAccessPolicy`.
4. Create a client secret (Certificates & secrets) and copy its value straight away.

Then open **Advanced: connect with an app registration** on the card and paste the tenant id, client
id, client secret and mailbox address. Settings saved before sign-in existed keep working this way.

The same section holds **your own app for sign-in**: an operator who does not want the built-in
Keelson app enters the client id (and tenant) of their own registration: platform "Mobile and
desktop applications", **Allow public client flows: Yes**, delegated permissions `User.Read`,
`Mail.Read.Shared` and `offline_access` (and the two group permissions for group mailboxes).

## Settings and where they are stored

| Setting | Meaning |
| --- | --- |
| `auth` | `signin` (default for a new connection) or `app`. Settings saved before it existed, with an app registration in them, are `app` |
| `mailboxes` | The chosen mailboxes: `[{"address": ...}]` on save; each is checked, and its kind is kept |
| `signin_client_id`, `signin_tenant` | Your own app for sign-in, instead of the built-in one; tenant default `organizations` |
| `tenant_id`, `client_id`, `client_secret` | An app registration (`auth: app`). Blank secret on save keeps the saved one |
| `mailbox` | One mailbox's address, as saved before `mailboxes` existed (still read) |
| `start_date` | `YYYY-MM-DD` (or a date and time with a zone). Nothing older is read |
| `interval_minutes` | 1 to 1440, default 2 |
| `enabled` | Nothing syncs while off |

Settings are private to the machine, never in the contract or git: `connectors/<Entity>.json`
beside the database, in a private folder, each file mode 0600. The sign-in (the refresh token) is
in `connectors/<Entity>.token.json`, also 0600, written atomically; a new refresh token is saved
before the access token it came with is used. Neither the secret nor the refresh token is ever
returned by status, REST, MCP or the CLI, written to a log, or left in an error message; a request
cannot set the refresh token. The saved position in each mailbox (Microsoft's change links, or a
group's watermark, which hold no secret) is kept with the status.

## Status and alerts

Settings > Connectors (build scope and up can read it; only an owner can change settings, check or
sync) shows, for each connector entity: whether it syncs and, if not, why in plain words (not set
up, settings incomplete, no start date, turned off, or the server cannot sync); the last sync and
the next; the counts of the last run and the totals (new, updated, unchanged, removed, failed); the
last error; the items that failed with their errors; and a banner while a run is in progress.

Admins get a notification, in the app and as a push on each device where they turned
notifications on (linking to `#/Connectors`), when:

- the provider no longer accepts the saved sign-in: at once, because it cannot come back by
  itself ("Mail sync stopped: sign in to Microsoft again", naming the mailboxes, the time in the
  app's time zone, the account and Microsoft's reason, and saying to press **Connect again**).
  A sync already stopped this way when the server starts is told by the loop, once;
- any other error has made the sync fail for 15 minutes (once), with the last error and when it
  last read;
- it works again after either (once), with how many new items came in;
- items fail for the first time (once, until none fail).

Sending tells the admins too, once per stretch (see "Sending email" below).

## REST, MCP and CLI

Everything the screen does is also available to other clients.

| Call | Scope | What it does |
| --- | --- | --- |
| `GET /api/v1/connectors` | build or owner | Status of every connector entity. Admins also receive [`jobs`](spec.md#471-connectors). Without the native server: `{"available": false, "note": "..."}` |
| `GET /api/v1/connectors/jobs` | admin with build scope or higher | The same `jobs` block, for background worker health and queue status |
| `POST /api/v1/connectors/jobs/restart` | owner | Requests a tick now or after the active tick finishes. Respawns an exited worker. Returns `{requested, respawned}` |
| `PUT /api/v1/connectors/<Entity>/settings` | owner | Any of the settings above; returns the entity's status. A missing or empty `client_secret` keeps the saved one. 400 `invalid_settings` with a message |
| `POST /api/v1/connectors/<Entity>/check` | owner | `{"ok": true, "message": "..."}` |
| `POST /api/v1/connectors/<Entity>/sync` | owner | `{"started": true}`. 409 `sync_running` or `not_ready` with a message |
| `POST /api/v1/connectors/<Entity>/reread` | owner | Read again. Body optional `{"since": "YYYY-MM-DD"}`. `{"entity", "marked", "rereading"}` |
| `POST /api/v1/connectors/<Entity>/connect` | owner | Starts a sign-in: `{"state": "waiting", "user_code", "verification_uri", "expires_at", "interval"}`. `{"admin": true}` asks for group access. While one waits, the same code comes back |
| `GET /api/v1/connectors/<Entity>/connect` | owner | `not_connected`, `waiting` (with the code), `connected` (`account`), `needs_admin`, or `failed` (`message`) |
| `POST /api/v1/connectors/<Entity>/disconnect` | owner | Forgets the sign-in; records are kept |
| `GET /api/v1/connectors/<Entity>/mailboxes` | owner | The choices: `{"account", "choices": [{"address", "kind", "own"?, "needs_admin"?, "chosen"}], "shared_hint"}`; with `?verify=<address>`, that address's `kind` or 422 with why (`denied`, `not_found`, `needs_admin`) |

The sign-in runs on the server: the page only asks how it is going, so a reload or a second tab
sees the same sign-in. One at a time per entity. Status adds `auth`, `account`, `connected`,
`group_access`, `reconnect_needed`, and per mailbox its kind, last read and last error. There is no
MCP tool that starts a sign-in: a person must do it.

**Read again.** After a connector fix, items already read can be read again to refresh their
`from:` fields (the mail direction, attachments): `POST .../reread` marks the entity's items that
are neither failed nor removed (with `since`, those first seen on or after that date) and returns
how many (`marked`). The next runs ask the source for them with the failed ones, on a run's first
pull: at most 100 per run (`REREAD_PER_RUN`), oldest first, so a large mark takes several runs.
The status field `rereading` counts those still waiting. A marked item is not a failure: it is never
in `failed_items`, `failed_count` or the totals and raises no alert; its mark is cleared once it is
read. Only an item that fails when read again becomes an ordinary failed item.

MCP tools: `connector_status` (build scope, with `jobs` for admins), `connector_sync_now`
and `connector_reread` (owner), and `connector_restart_jobs` (owner).

CLI, from the machine that holds the database:

```
keelson connector status [--contract contract.yaml] [--db keelson.db]
keelson connector sync <Entity> [--contract contract.yaml] [--db keelson.db]
keelson connector ingest <Entity> <changes.json> [--contract contract.yaml] [--db keelson.db]
keelson connector connect <Entity> [--admin] [--mailbox <address>]... [--contract ...] [--db ...]
keelson connector disconnect <Entity> [--contract contract.yaml] [--db keelson.db]
keelson connector reread <Entity> [--since <YYYY-MM-DD>] [--contract contract.yaml] [--db keelson.db]
```

`connect` prints the address and the code and waits for the sign-in; then it saves the mailboxes
given with `--mailbox` (each checked first), or lists the ones the account can choose.

`status` prints the status as REST gives it. `sync` runs one sync here with the saved settings.
Only one run per entity happens at a time (the loop, Sync now, `sync` and `ingest` share a lock).

### `keelson connector ingest`

Applies a file of changes to an entity, exactly as its connector would: as the app itself, through
the normal write path, one item at a time. It is for tests, and for loading items from another
system. The saved position of the connector is not touched. The file is a list of changes (or
`{"changes": [...]}`):

```json
[
  {"id": "item-1", "facts": {"subject": "Hello", "text": "Made-up body", "from": "someone@example.test",
                             "at": "2026-11-01T09:00:00Z", "direction": "IN", "has_attachments": false,
                             "auto_reply": false, "list_mail": false}},
  {"id": "item-2", "removed": true}
]
```

`id` is the provider's id for the item. A new id creates a record; a known one updates only the
fields whose fact changed (nothing is written when none did); a fact left out leaves its field as
it is. A removed item is kept and flagged. A file fact is `{"name", "mime", "data": "<base64>"}`
or `{"path": "<file next to the changes file>"}`. Items that fail are reported and tried again the
next time they are ingested; the others are applied.

## Filing mail

A mail arrives with no customer. A CRM contract can file it with automations that run when it
is created, by exact matches only. For example:

- `file_mail`: the conversation already filed, then the sender a known contact, then (your own
  staff writing) a known contact among the recipients, then the sender's domain used by contacts
  of exactly one customer, never a domain listed in a **Mail domains** entity (yours, free mail,
  not a customer, form services). A sender from a NOT_A_CUSTOMER domain is marked so. A `filing`
  field (NOT_FILED, FILED, NOT_A_CUSTOMER) says where each mail stands; filter the Mail list on it.
- `file_form_mail` and `form_mail_deal`: a website form's mail (sender's domain FORM_SERVICE)
  files to the contact with the form's Email, or makes a LEAD customer and its contact; the
  contact page's form also opens a deal.

Such rules should never change a customer already set. The rest is filed by people, or by an
external AI agent holding a role that may set only `customer`, `contact`, `deal` and `filing`. The
language these use (`find`, a step's `if`, `as:`, `labelled`, `unique_code`, `shares`) is in
`docs/design-automations.md`. To file mail that was synced before: `keelson automation
run-existing file_mail` (and `file_form_mail`), after a backup.

Write contract test cases for each rule and run them with `keelson test` (guide:
`docs/contract-tests.md`).

## Limits

- Several mailboxes per entity, read with one sign-in. Records of a mailbox that was there before
  `mailboxes` existed keep Microsoft's own ids; every other mailbox's ids are `<address>|<id>`, so
  the same mail in two mailboxes is two records. Taking a mailbox off the list stops reading it and
  keeps its records.
- Shared mailboxes cannot be listed by Microsoft Graph; they are typed.
- A sign-in stops on a password change or reset, 90 days unused, or a revocation: sign in again.
  A tenant that blocks device sign-in must use an app registration.
- Sync runs only in `keelson serve` on one native server with SQLite. The Cloudflare Worker build
  and a PostgreSQL deployment shared by several servers do not sync; the contract still validates
  there, and the status says why.
- On a first sync with a start date, Microsoft returns at most 5,000 mails per folder. For a
  mailbox with more history, set the start date later, or load the older mail with `ingest`.
- File attachments over 25 MB, and inline images, are named in `attachment_names` only.
- Microsoft's throttling (429 and 503) is honoured with its `Retry-After`, then the run stops and
  tries again on the next turn.
- Not built yet: live push from Microsoft, calendar, Gmail, IMAP, and
  filing rules (use automations).
- Tested against a stand-in for Microsoft with made-up messages, not against a real mailbox. Check
  the first sync by hand, on a copy of the data, before relying on it.


## Sending

A sending entity names a connector with send capability, a named lifecycle move, and three
result states.

```yaml
send:
  connector: microsoft365.mail
  on: queue
  results: { sent: Sent, failed: Failed, unknown: Unknown }
  recipients: { entity: Recipient, address: email, kind: kind }
  cc_fields: [copy_to]
lifecycle:
  field: stage
  initial: Draft
  lock_states: [Sending]
  transitions:
    - { name: queue, from: [Draft], to: Sending }
    - { name: sent, from: [Sending], to: Sent, roles: [connector] }
    - { name: failed, from: [Sending], to: Failed, roles: [connector] }
    - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
    - { name: recovered_sent, from: [Unknown], to: Sent, roles: [connector] }
    - { name: recovered_failed, from: [Unknown], to: Failed, roles: [connector] }
```

Declare a move from the queue move's target to each result, plus explicit moves from Unknown
to Sent and Failed for the outcome of a later lookup. Include `connector` in each result
move's roles. Use `lock_states` to hold the draft and its parts still while a send is
pending. The connector uses the normal record write path for result moves and their fields.

The recipient entity must be a `part_of` child and have the named email and enum fields. The enum
must include `TO` and `CC`. Every non-empty email in `to_fields` is added as To and every one in
`cc_fields` as CC, computed email fields included (`to_fields: [contact_email]` with
`contact_email` worked out as `contact.email`). An email needs at least one To; a reply with none
goes to the sender of the mail it answers, as Reply does in a mail program. A sender needs a connected account with permission to send. The owner sets the
mailbox allowlist `send_from` with `PUT /api/v1/connectors/<Entity>/settings` or MCP
`connector_settings`.

| Mapping | Fact | Field type | Value |
| --- | --- | --- | --- |
| `to` | `from` | email | Sending mailbox, required |
| `to` | `from_name` | text | Sender's display name |
| `to` | `subject` | text | Subject, required |
| `to` | `text` | text | Plain text body, required |
| `to` | `signature_html` | text | HTML signature appended after the body (see "The HTML signature") |
| `to` | `reply_to` | ref | Record of an entity filled by a mail connector |
| `to` | `attachments` | file, multiple | Uploaded files |
| `to` | `attach_document` | ref | Record with a kept document. The newest version is sent, as PDF when kept in that format |
| `from` | `error` | text | Failure or uncertainty in plain words |
| `from` | `sent_at` | datetime | When the provider sent the mail |
| `from` | `internet_message_id` | text | The sent mail's Message-ID |

Use stored or computed fields for `to:` and optional stored read-only fields for the results.
The worker escapes text and turns line breaks into `<br>` in the HTML part. It cleans the signature
at send time, keeping `p br b strong i em a span div table tr td img` and HTTPS links and images.

**The HTML signature.** The body text is escaped and set in Arial 14px. The signature follows it, kept
to what a mail signature needs: the tags `table tbody tr td div span p br b strong i em a img hr`;
`style` and `title` on any of them; table and cell layout (`width`, `height`, `cellpadding`,
`cellspacing`, `border`, `align`, `valign`, `colspan`, `rowspan`, numbers and keywords only);
`img` `src` (https only), `alt`, `width`, `height`; `a` `href` (https, mailto or tel). Inline CSS is
kept one declaration at a time, and only one that cannot fetch, run or escape: every `url(` a
complete https one; no `expression(`, `javascript:`, `@import`, `behavior`, `-moz-binding`,
`image-set(`, `attr(`, CSS escapes, comments, braces, `position` or `z-index`. Scripts, styles
sheets, frames, forms, event handlers and other links are removed. A contract may give new mail and
replies different signatures with a worked-out field
(`if(reply != null, profile.reply_signature, profile.signature)`).

A `to: reply_to` field adds the customer's side of the thread below the reply text and signature.
A reply is sent with the subject "RE: " and the answered mail's subject (earlier RE:, FW: and Fwd:
prefixes removed), whatever the record's own subject says, so mail programs keep it in the same
conversation.
The send move checks that the person can read the answered mail. The worker reads the rest of
the thread as the person who made the send move: an older message they may not read (filed on a
customer they cannot see, or not filed at all when their role sees only filed mail) is left out.
When no person is known (an API key with no creator), only the answered mail is quoted.
The quote includes the answered mail even when it is `OUT`, plus incoming mail dated at or before
it. If the answered mail has no thread value, or the entity does not map `thread`, only the answered
mail is quoted. The worker quotes up to 20 messages, newest first, with one copy per
`internet_message_id` or per record id when there is no Message-ID.

Each quoted message shows From, Sent in `app.timezone`, To (the sending mailbox if the fact is
empty), and Subject. The plain-text part uses a text version of the signature, leaves a blank line
before the quote, and separates blocks with blank lines. The HTML part uses a horizontal rule,
bold labels, and escaped mail text. The worker trims older history at the first quote marker. It
recognises an `Original Message` line with two or more dashes on each side, a line of five or more
underscores, a `From:` line followed by `Sent:` or `Date:`, or an `On … wrote:` line. An all-quote
body is kept. Each quoted body is capped at 8,000 characters with `…[truncated]` when cut.

The queue is written in the same save as the lifecycle move. Each attempt uses its own
`X-Keelson-Send` tag. A known temporary failure retries after 1, 5 and 30 minutes, waiting
longer when the provider asks. When acceptance is uncertain the worker searches Sent Items by
tag starting two minutes before the attempt. A match settles the result. A complete empty result
counts after three minutes and must be confirmed by another complete empty result at least ten
minutes later. When the connector cannot look, the mail stays Unknown for a person to check.
A failure before anything reached the provider (the sign-in service gave no usable answer, or the
send request could not find the provider's address) is also retried after 1, 5 and 30 minutes:
nothing was sent. A sign-in refusal ends that send attempt and records Failed. For a send-only
connector, the server checks the saved sign-in immediately for Microsoft's reason. If sendMail
answered `401`, a successful immediate token refresh leaves **Sign in again** visible until a later
scheduled check succeeds or an owner signs in again.
The person who queued the mail is notified of a final failure or an unknown result. The
notification names the email and gives the error, when the person may still read the email.
Admins get one **Email sending stopped** notification per outage, whether a check detects it
first or a send fails because of the connection. They get one **Email sending working again**
notification when sending resumes. An error specific to one email, such as a bad address or a
large attachment, goes only to the person who queued it.

For a send-only connector, a new sign-in or a successful health check that clears **Sign in again**
marks a resend. Once the sender is ready, the worker checks all of these conditions.

- The latest attempt for the record used this connector, failed in the past seven days, and
  its result was applied without error. The log says **Sign in again to allow sending** and the
  provider code is blank or `401`. The record has at most three such failures in that window.
- The record is in the configured Failed state at exactly one version after the attempted
  send. All recipient lines are valid and the To and CC lists match the logged recipients,
  either before or after filling a reply's To from the answered mail.
- The send move must include the configured Failed state in its `from` list.
- The From mailbox, sender name, subject, message text and signature still match what the
  worker prepared for the failed attempt. Emails that failed before this upgrade stay Failed
  for a person to review and resend.
- Each attached kept document was rendered at or before approval, and a reply's thread
  contains no outgoing mail later than approval. Approval time for these checks is the
  creation time of the first attempt for that record version.
- The mailbox is still in both `send_from` and the connector's sender choices. The person
  who queued it still has an account, can update the email, has any role the send move
  requires and passes its current guard as a screen user. They can still read the attached
  document records and the answered mail. The email passes the current invariants with
  links and computed values.

Eligible emails go back to Sending with their original approval and a new attempt and tag.
Each person gets one notice listing up to ten of their emails, with names only for records
they can read. Any other email stays Failed for a person to review and send from its record.
A startup with a healthy sign-in alone leaves Failed emails as they are. The AI agent can
review the log and status. Approval and manual resend still follow the contract's existing moves.

Read attempts newest first with `GET /api/v1/connectors/<Entity>/sends?limit=&offset=` or
`connector_sends` in MCP. Both need build scope or higher. The log keeps the record id,
mailbox, intended recipients, time, state, plain error and provider code. The response includes
the record's `label` if the caller can read it. Message text and
credentials stay out of the log.

Preview a sending record with `GET /api/v1/records/<Entity>/<id>/email` or
`preview_email` in MCP. It returns the draft as the caller may see it, with the
subject, recipients, text, HTML and attachment details. Check `problems` for anything
that prevents building the email. Review uses the intended recipients on a test server.
The record stays in its current stage and no attempt is queued.

A server started without `--production` sends only to `KEELSON_SEND_REDIRECT`. A redirected
message starts with `[TEST] ` in its subject and lists the original recipients at the top of
the body. It keeps the reply quote and omits the original message's threading headers. Without
a redirect the worker fails the send.

### Microsoft 365

In Settings → Connectors, sign in on the **sending entity** with a work or school account.
It has its own `connectors/<Entity>.json` and sign-in, even if another entity reads the same
mailbox. The app registration in Entra needs the delegated `Mail.Send.Shared` permission,
which does not require admin consent. Sign in again after adding it. An older sign-in can
still read mail while missing permission to send. [Microsoft Graph permissions](https://learn.microsoft.com/en-us/graph/permissions-reference#mail-send-shared)

For a shared mailbox, grant the signed-in account Send As or Send on Behalf in Exchange.
Sending through the shared mailbox's Graph endpoint also requires Full Access. Graph cannot
list the account's Send As rights. The `can_send_from` list in connector status and settings
shows the signed-in address and the saved user or shared mailboxes. Set `send_from` to the
addresses the server may use from that list. Exchange checks sending rights on each send.
[Microsoft Graph shared mailbox permissions](https://learn.microsoft.com/en-us/graph/outlook-send-mail-from-other-user)

Microsoft 365 group mailboxes are excluded from sender choices. Posting into a group thread
requires `Group.ReadWrite.All`. Keelson answers group mail with a new `RE:` email from an
allowed mailbox. A reply to a user or shared
mailbox uses MIME to carry both text and HTML, plus the original message's thread headers.
If the encoded MIME, including the quote, exceeds 4 MB, it goes as a new `RE:` email and mail
clients can group it by subject. Each inline attachment can be up to 3 MB. Graph's JSON request
takes one body, so new emails send the HTML body when it is available and use plain text otherwise.
[Microsoft Graph message body](https://learn.microsoft.com/en-us/graph/api/resources/itembody?view=graph-rest-1.0)

| What the email log shows | What it means |
| --- | --- |
| Sent | Microsoft accepted the email (`202`). It returns no Message-ID. A later Sent Items lookup for an Unknown attempt records the Message-ID it finds. A reading entity can map `keelson_send` to link the synced copy to its send attempt. |
| Sign in again to allow sending | The sign-in is missing sending permission, is expired, or Microsoft rejected it (`401`). Reconnect the sending entity. |
| The signed-in account has no Send As right on the mailbox | Exchange refused delegation (`403`). Check Send As or Send on Behalf for that account. For other `403` access errors, check the app consent and mailbox rights. |
| Microsoft 365 group mailboxes cannot send email | Choose a user or shared mailbox as the sender. |
| The attachment is larger than 3 MB | The file must be reduced before sending. |
| Microsoft's error message (`400`) | Microsoft rejected the request. Correct the issue described in the log. |
| Microsoft 365 is limiting how fast email can be sent or is temporarily unavailable (`429` or `503`) | The worker retries and waits at least as long as Microsoft's `Retry-After` asks. A `504` (gateway timeout) is not retried: Microsoft may already have taken the email, so it is looked up in Sent Items first. |
| sign-in failed: the Microsoft sign-in service could not be reached (why) | The sign-in service gave no usable answer: a network fault (`Dns Failed`, `Connection Failed`, `Io`) or an answer that was not a sign-in result. The sign-in is first asked once more on a new connection; sign-in and sending each open their own connection, never an idle one that may have quietly died. Nothing was sent; the worker retries after 1, 5 and 30 minutes. If it keeps failing, check this machine's connection to `login.microsoftonline.com`. |
| Unknown | A timeout, a lost response, or another server error left acceptance uncertain. The worker checks up to five pages of Sent Items by tag. Leave the attempt for lookup or verify Sent Items before sending again. |
