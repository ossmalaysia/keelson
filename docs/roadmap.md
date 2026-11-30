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

1. **Rules for real business processes.** Date and time: a date-and-time
   field, `today()`, days between two dates, adding days. `if(condition, a, b)`
   for tiers such as tax-exempt items or approval limits. Totals over only some
   child records, such as leave days taken where the status is Approved.
   Reading a value through a link, such as `product.price` or
   `customer.credit_limit`. Unblocks leave balances, SLAs, overdue flags and
   pricing.
2. **Approvals.** Limit a stage move to roles ("only a manager approves"),
   let a move's condition use the person acting (amount limits, "not your own
   request"), and fill in fields on a move, such as `approved_by` and
   `approved_at`, or copy values from a linked record (the price or tax rate
   at the time of the order) so later changes do not alter it.
3. **Automatic document numbers.** Numbers such as `INV-2026-0001` for
   quotations, orders and invoices, unique even when two people save at once.
4. **Header and lines kept together.** Re-check a parent's rules when one of
   its lines changes, lock the lines of a locked record, and save several
   records in one step: a quotation with its lines, a quotation turned into an
   invoice, a goods receipt that updates stock.
5. **Automations, webhooks and reminders.** Run a step or call another system
   when a record is created or moves to a new stage, and on a schedule:
   notify the manager when a deal is won, escalate a job past its SLA.
6. **Asset library.** Upload a logo, stamp, letterhead or font once, by name,
   and use it in documents and other places. Every replacement is kept as a
   version that can be restored, and each asset shows where it is used.
   Replacing an asset needs an admin: an AI client or builder can only
   propose. Stamps and signatures can be limited to printing on documents, so
   they cannot be downloaded.
7. **Documents: quotations, invoices, orders, certificates.** Templates kept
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
8. **Team-based access.** Rules such as "my team's deals" or "my manager
   approves", based on teams or reporting lines, and access that follows a
   link ("technicians see the customers of their own jobs").
9. **Lists, reports and Excel.** Filter by range (dates from and to, amounts
   above a value), by several values, and totals by group for dashboards;
   filtering, sorting and paging done in the database so large tables stay
   fast; import and export CSV; change many records at once.

## Later

10. **A fuller built-in screen.** Filter controls, saved views, a board by
   stage and a simple dashboard, for teams without their own front-end.
11. **Two-factor sign-in and password reset by email.** For workspaces that
    are reachable from the internet, such as a Cloudflare Worker.
12. **Malaysian e-invoicing.** Send invoices to LHDN MyInvois and show its
    validation QR code on the PDF. Builds on items 3, 5 and 7.
13. **Easier contract editing.** Pick a field type from a list, autocomplete
    for entities, fields, roles and stages, and errors shown on the line before
    you propose the change, with previews of templates and assets.
14. **More field types and exact money.** Several-choice and tag fields, a
    percent field, and money stored as an exact decimal instead of a floating
    point number.
15. **Attachment storage.** An S3-compatible store for servers without a local
    disk, and removal of files no longer attached to a record after a
    retention period.

## Recently done

What each release added is in the [release notes](https://keelson.ossmalaysia.com/releases)
(source: [`release-notes.json`](../release-notes.json)).
