# Roadmap

What we are considering next. These are possible items, not commitments: no
dates, and the order can change with feedback. Open an issue to tell us which
matters most to you.

The order follows one test: which common business apps can be built on
Keelson without workarounds. We sketched six (CRM, quotation to invoice,
purchase approval, inventory, leave applications, field service). All six can
store their data today; what stops them is rules that need dates, the person
acting, other records, or time passing.

## Next

1. **Reading values through a link: access rules.** Lookups are done:
   `product.price` and `customer.credit_limit` in computed fields, rules,
   guards and a rollup's `where`, copying a linked value when a record moves
   to a stage, and numbers such as `{customer.code}-{yyyy}-Q{seq:4}`. Access
   rules follow links too (`account.owner.login == user.name`), and a lookup
   or total across such a link stays visible when the two entities' rules
   match. What remains is hiding a lookup only from the records a person
   cannot read, rather than from anyone who cannot read all of them, when
   the rules do not match.
2. **Document numbers through a link.** Done with item 1.
3. **Header and lines kept together.** Done: a line marked `part_of` its
   header re-checks the header's rules when it changes and is locked with it,
   and `POST /api/v1/batch` saves several records in one step (a quotation
   with its lines, a quotation turned into an invoice). What remains: batches
   on the Cloudflare Worker, and copying a quotation's lines into an invoice
   in one move rather than one operation per line.
4. **Automations, webhooks and reminders.** Run a step or call another system
   when a record is created or moves to a new stage, and on a schedule:
   notify the manager when a deal is won, escalate a job past its SLA.
   Design: `docs/design-automations.md`, in three parts. Part 1 done:
   `automations:` fired by a record created, changed or moved, whose actions
   update the record or its `part_of` parent, make a move or create a record,
   acting as a declared role through the normal rules; a queue with retries,
   loop limits and a pause switch, run on every host; runs over the API and
   MCP. Part 2 done: date triggers (`date:` with `before`/`after`, armed as
   future queue rows, never firing for history) and schedules (`every:` with
   `for:`, catching up once). Remaining: the Build -> Automations screen;
   webhooks and email after that.
5. **Asset library.** Done in its first form: a logo, stamp or signature is
   uploaded once by name, every replacement is kept as a version that can be
   restored, each asset shows which documents use it, and stamps and
   signatures can be limited to documents (no download). Fonts (`kind:
   font`, TTF or OTF) are assets too, for PDFs in scripts the built-in Latin
   font lacks. Remaining: letterheads, and a way for an AI client or builder to propose a
   replacement for an admin to approve (today only an admin uploads).
6. **Documents: quotations, invoices, orders, certificates.** Done in its
   first form: described in the contract as a layout of blocks (header,
   boxes, table with totals, terms, images, text) that admins and AI clients
   can read and write, or as a free HTML template for the advanced case, and
   approved like any other change; a PDF drawn by Keelson itself from a
   layout (no browser, on every host including the Cloudflare Worker), with
   real font metrics, a table header repeated on each page, Page N of M,
   A4/A5/Letter/80 mm receipt pages, PNG and JPEG images, and a subset of
   the built-in Latin font or a font asset embedded; an audience per document (internal, customer, supplier), so
   internal fields such as cost or margin never appear on what goes out,
   whoever prints it; the document kept exactly as it was when the record
   makes a move such as Issued, with a new version on a re-issue; images from
   a record. Remaining: text shaping in PDFs for scripts that join letters
   (Tamil, Arabic), a PDF of a free HTML template, language and number
   formats per document, QR codes, emailing a document, many at once (such as 50
   certificates), appending a terms PDF, and the invoice and credit note
   rebuilt from Anchor Sprint's own.
7. **Team-based access.** Rules such as "my team's deals" or "my manager
   approves", based on teams or reporting lines, and access that looks at
   the records linking to this one ("technicians see the customers of their
   own jobs"). Access that follows a link outward ("the jobs of accounts I
   own or back up") is done.
8. **Lists, reports and Excel.** Filter by range (dates from and to, amounts
   above a value), by several values, and totals by group for dashboards;
   filtering, sorting and paging done in the database so large tables stay
   fast; import and export CSV; change many records at once.

## Later

9. **A fuller built-in screen.** Filter controls, saved views, a board by
   stage and a simple dashboard, for teams without their own front-end.
10. **Two-factor sign-in and password reset by email.** For workspaces that
    are reachable from the internet, such as a Cloudflare Worker.
11. **Malaysian e-invoicing.** Send invoices to LHDN MyInvois and show its
    validation QR code on the PDF. Builds on items 2, 4 and 6.
12. **Easier contract editing.** Pick a field type from a list, autocomplete
    for entities, fields, roles and stages, and errors shown on the line before
    you propose the change, with previews of templates and assets.
13. **More field types and exact money.** Several-choice and tag fields, a
    percent field, and money stored as an exact decimal instead of a floating
    point number.
14. **Attachment storage.** An S3-compatible store (R2, S3 or any compatible
    service) for servers without a local disk, and as an option on a local
    install that needs more space than its own disk, set in `.env` or Settings,
    with a one-time copy of the files already kept. Also: removal of files no
    longer attached to a record after a retention period; one stored file
    attached to more than one record (e.g. a mail attachment kept as a deal's
    RFP) without a second copy; and search inside files (the text of PDF and
    Word attachments), not only their names.

15. **CI/CD for apps built on Keelson.** A Keelson app is its contract, so a
    pipeline checks the contract, tests its rules, and delivers it to the running
    server; no app code to build and no schema migrations. Planned pieces, all
    commands any CI (or a plain local script) can run, and any AI can use:
    - `keelson test`: business-rule tests in YAML (act as a role, create, move,
      expect a value or an error) against a throwaway database.
    - `keelson plan --to <server>`: what a contract change does to the live app
      (the change report, before anyone approves it).
    - `keelson deploy --to <server>`: propose the change; a person approves it in
      the UI as today (optionally a dedicated deploy key approves, recorded in the
      history); rollback restores the previous version.
    - `keelson ci init --github | --gitlab | --local`: writes a ready pipeline
      (validate, test, plan, deploy) or a local script and pre-push hook.

16. **HTTPS with automatic certificates for private addresses.** An optional
    HTTPS listener (e.g. on a VPN or office address) with Let's Encrypt
    certificates obtained through a DNS provider (ACME DNS-01), for apps that are
    reached on a private network under their own domain. Built and tested but
    parked (branch `parked/https-certificates`) until a deployment needs it:
    behind a Cloudflare Tunnel, Cloudflare already provides HTTPS. Before merging:
    finish the security reviews and a real run against Let's Encrypt staging.

17. **Signing in to more backup providers.** Sign in with Cloudflare for R2
    backups is built (see [backups](backups.md)); a provider that only offers
    keys keeps using keys (AWS S3). Next: a public Keelson Cloudflare OAuth
    client with a verified domain, so an install needs no client of its own;
    Google Drive and Microsoft OneDrive as backup providers with their own
    sign-in, through the same sign-in layer.

18. **Backups for apps deployed as a Cloudflare Worker.** A Worker needs no
    sign-in or keys: it writes to R2 through a bucket binding in
    `wrangler.toml`. A Durable Object alarm runs the nightly backup, exports
    the workspace's SQLite, encrypts it with the same recovery key format and
    keeps the last N copies, and Settings → Backups shows status and restore
    as it does on a server. Cloudflare's own 30-day point-in-time recovery of
    the Durable Object stays as a second line of defence.

## Recently done

What each release added is in the [release notes](https://keelson.ossmalaysia.com/releases)
(source: [`release-notes.json`](../release-notes.json)).
