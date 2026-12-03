---
name: keelson-port
description: Port an existing app onto Keelson - move its data model, rules and records from its own database (PostgreSQL, SQLite) or a CSV export into a Keelson contract and workspace, prove nothing was lost, and cut over. Use when someone wants to replace or rebuild an existing system (CRM, quoting, invoicing, tickets, an in-house tool, a spreadsheet) on Keelson and keep its data.
---

# Port an existing app onto Keelson

This is a step-by-step guide for an AI assistant (any assistant, any tool)
or a person moving an existing app onto Keelson. The old app's data stays
where it is and is only ever read; Keelson gets a contract that describes the
business, and the records are loaded into it with their ids, dates, states and
numbers.

Read the Keelson build guide first for how Keelson itself works (the
contract, `keelson dev`, accounts, proposing changes): `keelson skills print
keelson`, or the MCP resource `keelson://skills/keelson`. Command details:
`keelson help source`, `keelson help import`, `keelson help export`, and
`docs/migrate.md` / `docs/import.md` in the Keelson repository.

## When to use this

- Someone has an app that already holds real data (its own database, or
  data they can export to CSV) and wants it running on Keelson.
- Not for a new app with no data: use the Keelson build guide alone.
- Not for keeping two systems in sync: this is a one-way move with a
  cutover date.

## The path

Do these in order. Steps 4 and 11 are a person's decision: stop and ask.

1. **Inspect the old system** (read-only):

   ```bash
   keelson source inspect env:LEGACY_URL --json > legacy-schema.json
   keelson source inspect ./export-folder            # CSV files: a short summary
   ```

   You get every table with its row count, columns and types, primary and
   foreign keys, enum values, and the distinct values of status-like columns.
   That is your starting point for both the contract and the map.

2. **Draft the contract** (`contract.yaml`). Model the *business*, not the old
   tables: one entity per thing people talk about (Customer, Deal, Quotation,
   QuotationLine), `ref` fields for the foreign keys, `enum` fields or a
   `lifecycle` for the status columns (use the inspected values), `money` for
   amounts, `numbering` for document numbers. Values the old app worked out
   (totals, balances, "days overdue") become `computed` fields or rollups,
   not stored fields. Tables that exist only for the old app's plumbing
   (sessions, job queues, caches, migrations) are left out.

3. **Validate it:** `keelson validate contract.yaml`, then run it with
   `keelson dev` and try the rules on a few made-up records.

4. **A person approves the rules.** Show the contract in plain words: the
   entities, which fields are required, the lifecycle and who may make each
   move, the computed values. Ask what the old app did that the contract does
   not (special approvals, rounding, numbering per year or per customer) and
   what it did that should *not* carry over. Do not continue until they agree.

5. **Draft the map** (`map.yaml`, below): one entry per entity, saying which
   table (or `SELECT`) its records come from and which column fills which
   field.

6. **Dry-run until clean:**

   ```bash
   keelson import --from env:LEGACY_URL --map map.yaml --db scratch.db --files-dir ./legacy-files --dry-run
   ```

   It checks the map against the contract and the source before reading any
   row, then checks every row. Fix the map (or the contract) and repeat until
   it reports no errors. Read every warning: columns nothing carries (map them
   or list them under `drop:` on purpose), required fields nothing fills,
   tables no entity reads. Tables and columns a `sql:` names (joins,
   subqueries, expressions) count as read; for a table it reads only through
   a view or function, add `uses: [table]` to that entity.

7. **Import into a scratch database** (a throwaway SQLite file, never the real
   server):

   ```bash
   keelson import --from env:LEGACY_URL --map map.yaml --db scratch.db --files-dir ./legacy-files
   ```

8. **Verify:**

   ```bash
   keelson import --verify --from env:LEGACY_URL --map map.yaml --db scratch.db --files-dir ./legacy-files --all
   ```

   PASS means every record is there both ways, every mapped field of every
   row matches, files match by checksum, and the totals in the map's
   `verify:` section agree. Add totals that matter to the business (sum of
   invoice amounts, count per status), with `source_sql:` for figures the old
   system works out itself. A total `by` a field passes only when every
   group is on both sides with the same total: a group on one side only
   fails, even at 0, so write `source_sql` groups as Keelson holds them
   (`upper(status)` if the map turns `sent` into `SENT`). Anything but PASS:
   fix and go back to step 6.

9. **Check it like a user would.** Create an account
   (`keelson user add --name checker --role owner --db scratch.db`), start
   `keelson serve --db scratch.db`, sign in, open a few records the person knows well (their biggest customer,
   last month's invoices), and compare with the old app's screens. Let the
   person do the same.

10. **Rehearse.** Delete `scratch.db` and its `files/` folder and run steps
    7-8 again from nothing, timing it. The real cutover is this rehearsal
    with fresh data.

11. **Cutover** (the person picks the time):
    1. freeze the old system: read-only, or everyone stops entering data;
    2. re-extract: if the map reads a copy or an export, take a fresh one now;
    3. import into the real Keelson workspace (stop its server first, or
       import into a new database that the server then uses);
    4. re-verify with `--all`; only a PASS lets the cutover go ahead;
    5. switch people over, and keep the old system read-only for a while.

## Writing map.yaml

```yaml
timezone: "+08:00"              # the zone the old app wrote timestamps in, if they have none
entities:
  Customer:
    from: customers              # a table, or sql: "SELECT ..." for joins
    where: "deleted_at IS NULL"  # optional row filter, in the source's SQL
    id_prefix: "cus_"            # optional, when ids of different tables would clash
    created_at: created_at
    updated_at: updated_at
    fields:
      name: name                                        # field: column
      code: { column: customer_code, trim: true }
      status: { column: state, map: { active: ACTIVE, lapsed: CHURNED } }
      country: { value: MY }                            # a constant
    drop: [legacy_flag, password_hash]                  # carried nowhere, on purpose
  Quotation:
    sql: "SELECT q.*, d.customer_id FROM quotations q JOIN deals d ON d.id = q.deal_id"
    id: id
    fields:
      number: number                                    # kept as it is; numbering carries on after it
      status: { column: status, map: { draft: DRAFT, sent: SENT, won: ACCEPTED, lost: LOST } }
      customer: { ref: Customer, column: customer_id }  # a link, by the other row's key
      deal: { ref: Deal, column: deal_id }
      currency: { column: meta, path: currency }        # inside a json column
      total: { column: total_cents, as: cents }         # 115005 -> 1150.05
      title: { template: "{customer_name} - {subject}" }
      pdf: { file: pdf_path, content_type: application/pdf }   # path under --files-dir
      scan: { file: scan_path, content_type: { column: scan_mime } }   # the type from a column
      signed_copy: { file: { base64: signed_b64 }, name: signed_name, content_type: { column: signed_mime } }  # bytes in the row
    documents:                                          # issued in the old app: final, served as its PDF
      quotation: { final_when: "status != 'DRAFT'", field: pdf }
verify:
  - { entity: QuotationLine, sum: unit_price }
  - { entity: Quotation, count: true, by: status }
  - name: invoiced total, as the old app reports it
    entity: Invoice
    sum: total
    source_sql: "SELECT SUM(total) FROM invoices WHERE status <> 'void'"
```

Rules of thumb:

- Keep the old ids (the default). Add `id_prefix` only when two tables that
  become entities linked to each other have overlapping ids, and then refs to
  that entity get the prefix automatically.
- Map every status value explicitly. A value with no entry stops the import
  and is listed; never "default" an unknown status away without asking.
- A field that holds the old app's figure for something Keelson computes:
  do not import it; add a `verify:` total so the two are compared.
- **A JSON column is never copied as text.** Split it (see "JSON columns"
  below). A JSON value read with `path:` keeps its numbers exactly as stored
  (`1020.00`, long ids): no need to cast them in `sql:` first.
- Text columns holding numbers with separators (`1,200.00`), dates in a local
  format (`05/01/2025`): convert them in `sql:` (`REPLACE(...)`, `to_date`),
  or in a custom step.
- Documents the old app already issued (a quotation sent, an invoice
  raised): add `documents:` to the entity, so each is kept as final (no
  DRAFT banner) and served as the copy the customer got: `field:` a file
  field holding the archived PDF, or `file:` a column with its path; with
  neither, Keelson draws it once at import and keeps that. `final_when` is
  an expression on the mapped record (`status != 'DRAFT'`). A later re-issue
  in Keelson keeps version 2; `--verify` checks the kept files by checksum.
- Run `keelson import --verify` after every change to the map.

The full reference (every key, how each type is converted, CSV specifics) is
in `docs/migrate.md`.

## JSON columns

Old apps often keep lists and small objects in one JSON column (`lines`,
`meta`, `bands`, `mail`). Keelson has no JSON type, on purpose (see
"Choosing the shape of the data" in the build guide). For each JSON column:

1. **Look at the real values, all of them.** `keelson source inspect`
   shows samples; also read the distinct key sets with a query on the
   source (`SELECT DISTINCT jsonb_object_keys(col) ...` on PostgreSQL,
   `json_each` on SQLite) and note which are always empty.
2. **Decide a home for every key**, with the person:
   - an **object** with fixed keys → typed fields on the same entity, named
     with a common prefix (`mail_from`, `mail_to`), mapped with
     `{ column: mail, path: from }`, and shown together with a `sections:`
     entry;
   - an **array** of items → a child entity with `part_of: true` to the
     record, one record per item, with an id made from the parent's id and
     the position (`{parent}_l1`, `{parent}_l2`) so a rerun gives the same
     ids. The map makes one record per source row, on purpose: the items
     of an array are written by a custom step (`--also lines.jsonl`, below),
     a short script that reads the source and prints the child records;
   - a key that is always empty, or the old app's copy of a value Keelson
     computes → not imported (add a `verify:` total for the second);
   - a list of plain words → one text field joined with `, `, or a child
     entity when people filter by them.
   A value that needs more than `path:` and `map:` can give (joining a list
   into text, a code in other letters, a value taken from the item that
   matches another row) is filled by the same custom step as a merge line
   (`"merge": true`), so the map still makes and verifies the record.
3. **Fail loudly on anything unplanned.** The step that splits the column
   stops on a key it does not know, or a non-empty value it was told is
   always empty; nothing is dropped silently.
4. **Verify**: count the child records against the array lengths in the
   source, and sum any money in them.

An app already loaded with JSON in text fields is fixed the same way:
`keelson export`, split with a script that also removes the old keys,
`keelson import --replace` (files already stored are reused, not copied
twice), then remove the old fields from the contract.

## What to leave to a custom step

The map copies and renames. When the move needs logic only this business has
(splitting one old record into two, rebuilding a history from an audit
table, merging duplicate customers by a rule, figures worked out a special
way), write a small script in any language that reads the old data and
writes JSON Lines in the import format:

```json
{"entity":"Customer","id":"cus_walkin","created_at":"2024-01-05T10:00:00+08:00","data":{"name":"Walk-in","code":"WALK"}}
```

and pass it alongside the map: `--also extra.jsonl` (on the import and on the
verify). Its records load in the same transaction as the mapped ones, with
the same checks, and the map's refs may point at them. Keep the script with
the map so the cutover can run it again.

When the script only works out *some fields* of records the map already
makes (a total the old app computed its own way), do not leave those rows
out of the map to rebuild them whole: let the map make them and write merge
lines that add the fields:

```json
{"entity":"Quotation","id":"q-41","merge":true,"data":{"issued_total":1150.05}}
```

A merge line may fill fields the map leaves empty or repeat a mapped value;
changing a mapped value needs `"override": ["field"]`. A merge line for a
record the map does not make, or a plain line with the id of one it does, is
an error. This keeps every mapped field checked against the source by
`--verify`.

`--verify` also compares a record of its own from `--also` with its source
row (one the map's `where:` leaves out) on every field the map defines, and
lists under "From a custom step" what it cannot check: fields the map does
not define, fields from merge lines, records with no source row. Read that
list with the person: it is the part of the move only the script vouches
for.

## Safety rules

- **The old system is only ever read.** Keelson opens a PostgreSQL source in
  a read-only transaction the server confirms, a SQLite file read-only, and
  CSV files for reading; it refuses any query that would write. Still: give
  it a read-only database account or a replica when you can.
- **Imports run on the command line, against the database, never through
  the API, MCP or a running server reached over a tunnel.** An import skips
  every business rule on purpose (records keep their states and numbers), so
  Keelson offers no API for it. Do not try to load records one by one
  through `create_record` instead: that applies today's rules to yesterday's
  data and loses ids, dates and numbers.
- **Credentials never go in git, the map, a prompt or a chat.** Put the
  source URL in an environment variable and use `env:NAME`
  (`--from env:LEGACY_URL`); Keelson never prints a source URL. Keep exports
  and `legacy-files/` out of version control too: they are the business's
  data.
- **Rehearse on a scratch database, cut over once.** Never import into the
  live workspace to try something.
- **Prove it with `--verify`.** A move is done when verify says PASS with
  `--all` on the real data, not when the import finishes.
- Ids are kept as they were, with any characters (`item:MYR`, `a/b`); a
  client of the REST API percent-encodes them in the path.
- `keelson export --out <folder>` writes every record back out in the import
  format. Take one before cutover tasks that touch a live workspace; it
  imports again unchanged.

## If you can only reach Keelson over MCP

An assistant connected to a Keelson server only through MCP (no shell on the
machine with the data) cannot run the import, by design. It can still do
most of the work:

- **Design the contract:** read the live one with `get_contract`, check a
  draft with `validate_change` (plain-language diff and impact on existing
  data), and submit it with `propose_change` for an admin to approve in the
  Keelson UI. `describe_app` shows the entities as they are now.
- **Draft the map** from what the person tells you about the old system, or
  from the output of `keelson source inspect --json` they paste in.
- **Hand the command-line steps to a person** with exact commands, in order:
  set the environment variable, dry run, import into a scratch database,
  verify, and what PASS looks like. Ask them to paste back the `--json`
  output of each step.
- **Read-check the migrated data** once it is on a server: `list_records`
  (with filters) and `get_record` to compare records the person knows,
  `explain_record` to see how computed totals came out. The same data is on
  the REST API: `GET /api/v1/records/<Entity>`, and the numbering series on
  `GET /api/v1/sequences`.
