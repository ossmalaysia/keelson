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
   to a stage, and numbers such as `{customer.code}-{yyyy}-Q{seq:4}`. What
   remains is letting an access rule follow a link (see item 7), and hiding a
   lookup only from the records a person cannot read rather than from anyone
   who cannot read all of them.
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
5. **Asset library.** Upload a logo, stamp, letterhead or font once, by name,
   and use it in documents and other places. Every replacement is kept as a
   version that can be restored, and each asset shows where it is used.
   Replacing an asset needs an admin: an AI client or builder can only
   propose. Stamps and signatures can be limited to printing on documents, so
   they cannot be downloaded.
6. **Documents: quotations, invoices, orders, certificates.** Templates kept
   in the contract and approved like any other change. Each document says
   which audience it is for (internal, or a customer or supplier), so
   internal fields such as cost or margin never appear on what goes out,
   whoever prints it. Moving to a stage such as Issued keeps the document
   exactly as it was, with its company details, tax rate and logo, and a new
   version supersedes the old one. Page size, language and number and date
   formats per document; images from a record, such as a signature captured
   on delivery; QR codes. A print view everywhere; PDF from the program and
   container. Later steps: emailing a document, many at once (such as 50
   certificates), and appending a terms PDF. Checked by rebuilding a real
   Anchor Sprint quotation, invoice and credit note.
7. **Team-based access.** Rules such as "my team's deals" or "my manager
   approves", based on teams or reporting lines, and access that follows a
   link ("technicians see the customers of their own jobs").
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
14. **Attachment storage.** An S3-compatible store for servers without a local
    disk, and removal of files no longer attached to a record after a
    retention period.

## Recently done

What each release added is in the [release notes](https://keelson.ossmalaysia.com/releases)
(source: [`release-notes.json`](../release-notes.json)).
