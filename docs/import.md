# Importing records

`keelson import` loads records that already exist in another system: a move to
Keelson where every record keeps its id, its dates, its state and its number.
It is a command-line tool only; there is no API for it.

```
keelson import [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] <records.jsonl>
               [--files-dir <dir>] [--dry-run] [--replace] [--lenient] [--check-refs] [--actor <name>]
```

It works on the database directly. Stop the server first if you can: while
the import runs it holds the database's write lock, and a server's writes wait
only a few seconds (SQLite) before failing.

The database is chosen as for `keelson serve`: `--database-url`, else the
`--db` file, else `KEELSON_DATABASE_URL` or `DATABASE_URL` from the
environment, else `keelson.db`. A flag always wins over the environment.

## The file

One JSON object per line (JSON Lines). Empty lines are skipped.

```json
{"entity":"Customer","id":"6f1c...","created_at":"2025-01-05T10:00:00+08:00","updated_at":"2025-06-01T00:00:00Z","version":4,"data":{"name":"Acme","code":"ACME"}}
{"entity":"Quotation","id":"9a2e...","data":{"number":"ACME-2025-Q0041","customer":"6f1c...","status":"ISSUED","pdf":{"file":"quotations/9a2e/v1/q.pdf","name":"Q0041.pdf","content_type":"application/pdf"}}}
```

| key | |
|---|---|
| `entity` | an entity of the contract (required) |
| `id` | kept as the record's id; a new one is made when it is left out |
| `created_at`, `updated_at` | ISO 8601 with a time zone; stored in UTC with milliseconds. Default: now |
| `version` | whole number, 1 or more. Default: 1 |
| `data` | the record's fields |
| `documents` | documents already issued in the old system, kept as final ([below](#documents-already-issued)) |
| `merge` | `true`: change a record that is already there, setting only the fields in `data` ([below](#changing-records-already-imported-merge-lines)) |

### Changing records already imported (merge lines)

A line with `"merge": true` changes a record that already exists instead of
adding one: only the fields in `data` are set, every other field keeps its
value (fields set in Keelson since the first import included). Its version
goes up by one, `created_at` is kept and `updated_at` is the one given or
now. A file field it gives (new files, or null to empty it) lets go of the
files that field held (other fields keep theirs); `documents` adds kept versions as on any line. Use it
to bring later changes from the old system into records that were imported
before and may have been worked on since (a top-up before a switch-over).

```json
{"entity":"Quotation","id":"9a2e...","merge":true,"data":{"status":"ACCEPTED","decided_at":"2026-12-05T00:22:05Z"}}
```

A merge line needs an `id` and refuses `created_at` and `version`. It needs
no `--replace`, and it fails (with nothing written) when there is no record
with that id. As on every line, no rules run (no lifecycle check, no
invariants, no automations); the value types, `unique` fields and numbers
are checked against the whole record, and a number it sets raises its
series. The audit log records `import merge: <fields>`.

## What is kept, what is checked

Kept exactly as given: the id, timestamps and version, the lifecycle field (any
state of the lifecycle), numbered fields, and `ref` values (they may point at
records later in the file, or at none; see `--check-refs`).

Checked: the entity exists; every field in `data` exists in the contract; each
value has its field's type (text, number, `true`/`false`, a `YYYY-MM-DD` date,
a datetime with a time zone, one of an enum's values, a valid email, phone or
web address); fields marked `unique` (numbered fields included) do not repeat.
`null` is accepted for any field.

Not run: lifecycle guards, a move's `set:`, automations, invariants, `required`
and `default` (except that a record with no lifecycle state gets the
lifecycle's `initial` one). Values for computed fields are ignored with a
warning: they are worked out from the data, as for any record.

After the import, a record is an ordinary record: its next write (an edit or a
move) checks the whole record, `required` fields, refs, users, invariants and
guards included. A record imported with a missing required value or a ref to
nothing is refused on its next write until that is fixed in the same write.
This is also why `unique` and the email, phone and web address formats are
checked on import rather than left for later.

The whole file is written in one transaction: if any line has a problem,
every problem is listed (with its line number) and nothing is written.

Each imported record gets one audit entry, with action `import`.

## Numbers

After loading, each numbering series is raised to the highest number imported
into it, so the next record carries on from there. Each value is read against
its field's pattern: with `pattern: "{customer.code}-{yyyy}-Q{seq:4}"`, the
value `ACME-2025-Q0041` belongs to series `ACME-2025-Q{seq}` at 41, and
`ACME-2026-Q0007` to `ACME-2026-Q{seq}` at 7. A value that does not follow the
pattern (a number from an older scheme) is kept as it is and moves no series.
A series is never lowered. `GET /api/v1/sequences` shows the result.

## Files

A `file` field takes `{"file": "<path>", "name": "...", "content_type": "..."}`
(a list of them when the field has `multiple: true`). The path is relative to
`--files-dir` and may not leave it. Each file is copied into Keelson's file
store and attached to the record, exactly as an upload would be; it then
downloads like any other. `name` defaults to the file's own name, and
`content_type` to one guessed from its extension. A file outside the field's
`accept` list is imported with a warning.

## Documents already issued

A record imported past its document's `freeze_on` move (a quotation already
issued in the old system) never made that move in Keelson, so its document
would be drawn from the record as it is now, with the DRAFT banner. Say that
it was issued, and with what, under `documents`:

```json
{"entity":"Quotation","id":"q41","data":{"status":"ISSUED","legacy_pdf":{"file":"q/q41.pdf"}},"documents":{"quotation":{"final":true,"field":"legacy_pdf"}}}
{"entity":"Quotation","id":"q42","data":{"status":"ISSUED"},"documents":{"quotation":{"final":true,"file":"q/q42.pdf"}}}
{"entity":"Quotation","id":"q43","data":{"status":"ISSUED"},"documents":{"quotation":{"final":true}}}
```

Each entry is kept as a version of that document, exactly as Keelson keeps
one when the move is made: the document is then final (`doc.final` true, no
DRAFT banner), opening it serves the kept version, and the next `freeze_on`
move (a re-issue) keeps version 2. Its source is one of:

| key | |
|---|---|
| `file` | the issued copy: a PDF (by its bytes) or an `.html` file, under `--files-dir` |
| `field` | the file a `file` field of the same line holds (`legacy_pdf` above); the bytes are copied, so the field and the document are independent afterwards |
| none | the document is drawn from the record at import (after every record of the file is in, so it lists lines that come later in the file) and kept |

A version kept from a PDF is that PDF, whether the document is opened as
HTML or `?format=pdf` (a template document too, which otherwise has no PDF);
`?format=json` gives the data object worked out from the imported record.
The version is listed with `"imported": true` and its `formats`
(`["pdf"]`, `["html", "pdf"]`).

Optional: `kept_at` (when it was issued; default the record's `updated_at`),
`kept_by` (who issued it; default the importing user), `filename`,
`version` (default: the next one). `"final": false` keeps nothing. Several
versions are a list, oldest first; that is how `keelson export` writes them,
with `html`/`pdf` paths and the `data`, `hidden` and `assets` each version
was kept with, so an export imports back byte for byte.

Checked: the document exists and has a `freeze_on`; at most one source;
`field` is a file field holding exactly one file on this line; paths stay in
`--files-dir`; a file is a PDF or HTML. A document drawn at import must draw
(an asset it shows must be uploaded first) or the import stops. Each kept
version gets an audit entry, `import document <name> version <n>`. With
`--replace`, a version already holding the same bytes (or, for one drawn at
import, any kept version) is left as it is, so a re-run adds nothing; a
`--dry-run` checks and draws each document but keeps nothing.

Who may open a kept version follows the same rule as for one Keelson issued:
it is kept as for someone who may read all of it, so a customer document
opens for whoever may read every field its audience is shown.

## Options

- `--dry-run`: do everything, then undo it: prints the counts, the numbering
  series it would raise and any warnings, and writes nothing (no files are
  copied). Opening the workspace still creates the database and its tables if
  they did not exist, and records the contract version, as `keelson serve` does.
- `--replace`: a record whose id already exists is replaced: its data,
  version and timestamps become the imported ones, and its old files are let
  go (its kept documents stay). Without it an existing id is an error, so
  running the same file twice fails instead of doubling up; with it a re-run
  is safe.
- `--lenient`: unknown fields are dropped and records of unknown entities
  skipped, each with a warning, instead of failing.
- `--check-refs`: list `ref` values that point at no record. They are reported,
  not refused; the records listed cannot be edited until the ref is fixed.
- `--actor <name>`: the name the audit log gives the import's writes and the
  files it stores (default `local`), e.g. `--actor topup`. It is only a label:
  whoever runs the command already holds the database.

## Databases

SQLite and PostgreSQL (`--database-url`); the tests import, export and import
again on both. The Cloudflare Worker build has no import.

## From another app's database, and back out

`keelson import --from <source> --map map.yaml` reads another app's
PostgreSQL or SQLite database, or a folder of CSV files, through a map and
loads the records through this same import; `--verify` compares the two
afterwards, and `keelson export` writes every record in this file format. See
[migrate.md](migrate.md).
