# Moving an existing app onto Keelson

The tools here move the data of an app that already exists (its own
database, or a spreadsheet export) into Keelson. Any AI, or a person, can
drive them: they are ordinary commands with JSON output.

```
keelson source inspect <source> [--json]                            what is in the old system
keelson import --from <source> --map map.yaml [--dry-run] [--json]  load it, through a map
keelson import --verify --from <source> --map map.yaml [--json]     prove it: PASS or FAIL
keelson export --out <folder>                                       all records as import files, and back
```

The guide for doing a whole move, step by step, is
[`skills/keelson-port/SKILL.md`](../skills/keelson-port/SKILL.md).

## Sources

A source is the system being moved off:

| source | given as |
|---|---|
| PostgreSQL | `postgres://user:password@host:5432/db` (or `postgresql://`), `?sslmode=` as for `--database-url` |
| the same, without the password on the command line | `env:NAME`: the location is read from the environment variable `NAME` |
| SQLite | the database file |
| CSV | a folder of `<table>.csv` files |

**A source is only ever read.** The engine enforces it, whatever a map says:

- PostgreSQL: the session default is set to read-only, and everything runs in
  one `READ ONLY, REPEATABLE READ` transaction (one consistent snapshot of the
  whole database). The server is asked to confirm the transaction is
  read-only before anything is read, and it is rolled back at the end. Every
  query, including a map's own `sql:`, is sent on its own as a subquery of a
  `SELECT`, so it can neither write nor end that transaction.
- SQLite: the file is opened read-only (a missing file is an error, never
  created) with `PRAGMA query_only`. A database in WAL mode is read through
  its `-wal` and `-shm` files, which SQLite creates beside it if they are not
  there; the database file itself is not changed. To leave its folder
  untouched, copy the file elsewhere first.
- CSV: the files are only read. Each `<table>.csv` becomes a table named after
  the file, held in memory: the first row names the columns, every value is
  text, and an empty cell is NULL. Quoting follows RFC 4180 (`"a, b"`, `""`
  for a quote, line breaks inside quotes); a leading byte-order mark is
  ignored.

A source location is never printed: messages say "the PostgreSQL source".

### CSV files

A spreadsheet export or a dump from a system with no database access works
the same way: put one `<table>.csv` per table in a folder and give the folder
as the source. The same map works for a database and for its CSV export, with
two differences, both because every CSV value is text:

- `where:` and `sql:` are SQLite SQL on text columns: `deleted = 'false'`,
  `CAST(amount AS REAL) > 0`.
- Values are converted from text by the field's type (below): `12500.50` to
  money exactly, `true`/`yes`/`1` to a bool, `2025-01-10 08:00:00+08` to a
  datetime. A timestamp without a zone needs `timezone:`.

With no primary key, an entity's key is the column named `id`, or the
column(s) given with `id:`.

## Inspect

```
keelson source inspect <source> [--json] [--no-samples]
```

Lists every table and view: its row count, primary key and foreign keys, and
each column's type and whether it may be empty. Enum types (PostgreSQL) come
with their values. For a text column whose values repeat (a status, a type,
a currency) and that has at most 20 distinct values, the values are listed
with how often each occurs; json columns (PostgreSQL) list the keys their
objects use. `--no-samples` leaves values and keys out (they are data).

Without `--json` it prints a short summary per table:

```
deals (3 rows, key id)
  link customer_id -> customers(id)
  id                           integer not null
  stage                        text not null  values: open (2), won (1)
```

`--json` prints one JSON document, the starting point for an AI writing the
contract and the map:

```json
{"source": "postgres",
 "tables": [
  {"name": "quotations", "kind": "table", "rows": 3, "primary_key": ["id"],
   "foreign_keys": [{"columns": ["deal_id"], "table": "deals", "references": ["id"]}],
   "columns": [
     {"name": "status", "type": "quote_status", "nullable": false, "enum": ["draft", "sent", "won", "lost"], "values": [{"value": "sent", "count": 1}]},
     {"name": "meta", "type": "jsonb", "nullable": true, "json_keys": ["currency", "terms"]}]}]}
```

PostgreSQL tables outside the `public` schema are named `schema.table`.

## Import through a map

```
keelson import --from <source> --map map.yaml [--contract contract.yaml] [--db keelson.db | --database-url postgres://...]
               [--files-dir <dir>] [--also extra.jsonl ...] [--dry-run] [--replace] [--check-refs] [--json]
```

A map file says which rows of the source become which Keelson records, field
by field. The command:

1. reads the map and checks its shape (every unknown key is named, with where
   it is);
2. checks it against the contract and the source, **before reading any row**:
   every entity, field, table and column it names exists; each `ref` fills a
   ref field pointing at that entity; constants and value maps give values the
   field accepts (enum values, lifecycle states); a file field has a
   `--files-dir`. It also warns about source columns nothing carries (map them
   or list them under `drop:`), required fields nothing fills, and tables no
   entity reads;
3. reads the rows and makes the records, listing every row that does not fit
   (a value that is not a number, a timestamp with no zone, a ref to a row that
   is not there, source values the value map does not cover);
4. loads them exactly as `keelson import` loads a JSON Lines file
   ([import.md](import.md)): one transaction, all or nothing; ids, timestamps,
   states and numbers kept; no rules or automations run; each numbering series
   raised to the highest imported number; one audit entry per record, action
   `import`.

`--dry-run` does all of it and writes nothing. `--replace`, `--check-refs` and
`--files-dir` work as for a JSON Lines import. `--json` prints the outcome as
one JSON document on stdout (errors included, then the exit code is 1):

```json
{"ok": true, "dry_run": false, "written": true, "source": "postgres", "records": 13, "from_also": 0, "files": 1,
 "entities": {"Customer": {"source_rows": 3, "created": 3, "replaced": 0}},
 "sequences": [{"entity": "Quotation", "field": "number", "series": "ACME-2025-Q{seq}", "next": 43}],
 "dangling_refs": [], "unused_tables": ["audit_log"], "warnings": []}
```

### map.yaml

```yaml
timezone: "+08:00"            # the zone of source timestamps written without one
entities:
  Customer:                   # an entity of the contract
    from: customers           # a table (or a view) ...
    id_prefix: "cus_"         # optional: put before every id (refs to Customer get it too)
    created_at: created_at    # optional columns for the record's timestamps and version
    updated_at: updated_at
    fields:
      name: name                                          # field: column
      code: { column: customer_code, trim: true }
      tier: { column: tier, map: { standard: STANDARD, gold: GOLD } }
      country: { value: MY }                              # the same for every record
    drop: [zoho_id, password_hash]                        # columns deliberately not carried
  Quotation:
    sql: "SELECT q.*, d.customer_id FROM quotations q JOIN deals d ON d.id = q.deal_id"
    id: id                    # with sql:, say which column is the key
    where: "status <> 'deleted'"
    fields:
      number: number                                      # a numbered field: kept as it is
      status: { column: status, map: { draft: DRAFT, sent: SENT, won: ACCEPTED } }
      customer: { ref: Customer, column: customer_id }
      deal: { ref: Deal, column: deal_id }
      currency: { column: meta, path: currency }          # a value inside a json column
      payment_days: { column: meta, path: terms.days }
      total: { column: total_cents, as: cents }           # 115005 -> 1150.05
      title: { template: "{customer_name} - {subject}" }
      notes: { column: tags, join: "\n" }                 # a list -> one text
      pdf: { file: pdf_key, name: pdf_name, content_type: application/pdf }
      sent_at: sent_at
  Ticket:
    from: tickets
    skip: true                # mapped, but left out of this run
```

Per entity:

| key | |
|---|---|
| `from` | a table or view of the source. For PostgreSQL outside `public`: `schema.table` |
| `sql` | instead of `from`: a `SELECT` (joins, computed columns). Read-only like everything else; each column needs its own name (use `AS`) |
| `where` | a SQL condition on the rows, in the source's own SQL (`NOT deleted` in PostgreSQL, `deleted = 0` in SQLite; for CSV it is SQLite and every column is text: `deleted = 'false'`) |
| `id` | the column holding each row's source key, or a list of columns (joined with `:`). Default: the table's primary key, else a column named `id` (CSV files have no keys). The source key becomes the record id |
| `id_prefix` | text put before every id, when ids of different tables would clash (`1` in customers and `1` in deals) |
| `created_at`, `updated_at`, `version` | columns for the record's own timestamps and version (default: now, 1) |
| `fields` | field by field, below |
| `drop` | source columns deliberately not carried, so they are not reported as forgotten |
| `skip` | `true` (or a reason): leave the entity out of this run |

Per field, the plain form `field: column` copies the column. The long form
takes exactly one source:

| key | |
|---|---|
| `column` | a column of the row |
| `value` | a constant |
| `template` | text from several columns: `"{first_name} {last_name}"` (`{{` for a brace). Empty columns are skipped; spaces are tidied. A numeric column is written without trailing zeros (`3.000` is `3`), text as it is |
| `ref` + `column` | a link: the column holds the other record's source key, and the other entity's `id_prefix` is applied. `by: code` looks it up by another column of that entity's rows instead of its key |
| `file` | the column holds a path relative to `--files-dir` (a json list of paths for a field with `multiple: true`). `name:` a column with the file's name, `content_type:` a fixed type |

and these, applied in this order:

| key | |
|---|---|
| `path` | into a json column (or json held as text): `terms.days`, `items.0.sku` |
| `join` | a json list becomes one text, joined by this |
| `trim` | `true`: surrounding spaces removed; empty text becomes no value |
| `map` | a value map: `{ source value: Keelson value }`. Keys are matched as text (`1:`, `true:` and `null:` work). A source value with no entry is an error that lists every such value; `unmapped: keep` keeps it as it is, `unmapped: null` leaves the field empty |
| `default` | the value when the source has none |
| `as` | how to read the value: `cents` (a whole number of cents to money), `epoch` / `epoch_ms` (seconds / milliseconds since 1970 to a date or datetime), `text` |
| `missing` | for `ref`: what to do when the row it points at is not there: `error` (default), `null` (leave empty, with a warning), `keep` (keep the id). For `file`: `error` or `null` |

A ref is resolved against the rows this map reads, records given with
`--also`, and records already in Keelson. A field filled with plain `column`
is never looked up.

### How values are converted

By the field's type in the contract:

- `number`, `money`: exact. PostgreSQL `numeric` arrives as its digits
  (`1020.00`); text must be a plain decimal (`1234.50`: no thousands
  separators or currency). A value is kept as a JSON number only when that
  number is exactly the value (about 15 significant digits); anything longer
  is refused, never rounded.
- `bool`: true/false, 1/0, and the texts `true`, `t`, `yes`, `y`, `1` (and
  their opposites), in any case.
- `date`: `YYYY-MM-DD`; a timestamp gives its day in the map's `timezone`
  (UTC when none is set).
- `datetime`, `created_at`, `updated_at`: ISO 8601 with a zone.
  `2025-01-05 10:00:00+08` and `2025-01-05T10:00:00Z` are both read. A
  timestamp with no zone (PostgreSQL `timestamp`, text in SQLite or CSV) needs
  `timezone:` in the map; without it the row is refused rather than guessed.
  Datetime fields are stored to the second (as Keelson stores them);
  `created_at` and `updated_at` keep milliseconds.
- text, enum, email, phone, url, user: the value as text; a json value as
  compact JSON text; a decimal without trailing zeros (`7.50` is `7.5`).
- The lifecycle field is an ordinary field here: map the source's status to
  the lifecycle's states. With no value, a record starts in the lifecycle's
  `initial` state.
- Numbered fields are kept as they are, and the numbering series carries on
  after the highest one ([import.md](import.md#numbers)).
- Computed fields are never imported: Keelson works them out. Check them
  with `--verify` instead.

### What a map should not do: `--also`

A map copies and renames. Logic that belongs to one business only (splitting
one old record into two, rebuilding a history from a log table, figures the
old system worked out a special way) is better done by a small script of your
own that writes JSON Lines in the import format ([import.md](import.md)).
Give that file with `--also extra.jsonl` (repeat it for several files): its
records load in the same transaction as the mapped ones, with the same checks,
and refs from the map may point at them. If any line of any file is wrong,
nothing is written.

## Verify

```
keelson import --verify --from <source> --map map.yaml [--also extra.jsonl ...] [--files-dir <dir>]
               [--all | --sample N] [--json]
```

Reads the source again through the same map (and the same `--also` files)
and compares it with what Keelson holds. It writes nothing, to either side.

Per entity of the map:

- the number of records the source gives and Keelson holds;
- ids both ways: records the source has that Keelson lacks, and records
  Keelson has that neither the source nor `--also` gives;
- field by field, for a sample of up to 200 rows spread over the whole table
  (`--sample N` for another number, `--all` for every row): every mapped
  field, with numbers compared exactly as decimals, plus `created_at`,
  `updated_at` and `version` where the map sets them. A file field is
  compared by name, size and SHA-256 checksum against the file in
  `--files-dir`.

Then each check under `verify:` in the map:

```yaml
verify:
  - { entity: QuotationLine, sum: unit_price }                  # one total
  - { entity: QuotationLine, sum: unit_price, by: quotation }   # a total per quotation
  - { entity: Quotation, count: true, by: status }              # how many per status
  - name: lines total, worked out by the old system
    entity: QuotationLine
    sum: unit_price
    source_sql: "SELECT SUM(unit_price) FROM quotation_lines WHERE NOT deleted"
```

| key | |
|---|---|
| `entity` | the entity checked |
| `sum` / `count` | a stored `number` or `money` field to total, or `count: true` |
| `by` | a field to group by: one total per value |
| `source_sql` | the source's own figure, read with this query instead of from the rows the map reads. One row with the total; with `by`, rows of (the group's value as Keelson holds it, its total) |
| `name` | how the check is shown |

Totals are exact decimal sums on both sides. Without `source_sql` the source
side is the total of the values the map gives (after `where`); `source_sql`
gives a figure worked out independently of the map, by the old system's own
SQL.

The result is PASS when every count, id, sampled field and check matches,
otherwise FAIL; the exit code is 1 on FAIL. The report is markdown (a table per
entity and per check, then each difference, at most 20 of each listed), or
with `--json` one JSON document:

```json
{"ok": false, "result": "FAIL", "source": "postgres", "compared": "all",
 "entities": {"Deal": {"result": "FAIL", "source": 3, "keelson": 2, "missing_in_keelson": ["deal_12"],
                       "not_in_source": [], "compared": 2, "differences": 0, "listed": []}},
 "checks": [{"name": "QuotationLine sum of unit_price", "result": "PASS", "source": "40850.15", "keelson": "40850.15",
             "groups": null, "differences": 0, "listed": []}],
 "warnings": []}
```

Run it right after an import, before anyone changes data: a record created
in Keelson afterwards is reported as "not in source".

## Export

```
keelson export --out <new folder> [--entities Customer,Quotation] [--contract contract.yaml]
               [--db keelson.db | --database-url postgres://...] [--json]
```

Writes every record of every entity (or of the entities listed) to
`<out>/records.jsonl`, in exactly the format `keelson import` reads, and each
attached file to `<out>/files/<file id>/<name>`. So an export imports again
unchanged, into a new database, onto another server, or back after a
rehearsal:

```
keelson import <out>/records.jsonl --files-dir <out>/files --db new.db
```

Each line keeps the record's id, `created_at`, `updated_at`, version and
stored fields; a file field becomes `{"file": "<file id>/<name>", "name": ...,
"content_type": ...}`. Computed values are left out (Keelson works them out
again), and so are values of fields the contract no longer has (named in a
warning). The folder must not hold an export already.

What an export does not carry: people and their accounts, API keys, the
audit log, contract history and approvals, and numbering counters. On import
each numbering series is raised to the highest number imported, so it carries
on; a counter that had been set further ahead by hand (`/api/v1/sequences`)
is set again by hand.
