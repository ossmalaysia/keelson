# Views and summaries (proposed 2026-12-05; revised after two reviews; for the owner's approval)

## Why
The owner wants numbers out of the data ("pipeline by stage", "unpaid by customer")
without building a dashboard (owner: "dashboard no need ... for customization can use
MCP plot in claude"). Keelson serves the numbers; AI clients draw charts over MCP.
Roadmap items 8 and 9; spec §4.12 (never built).

Contract option checked first: a rollup totals the children of one record; it cannot
group one entity by status or month, and a Customer rollup of invoices would mix MYR
and SGD. Lists filter by exact value only and return records, not totals.

## What it is
A summary is worked out fresh on every request from the records the person may read.
Nothing is stored (not a database view, not a counter table), so nothing goes stale.
One runner serves two doors:
- **Named views** in the contract: the agreed definitions ("pipeline" leaves out LOST).
- **`summarize`**: the same runner for ad-hoc questions, with structured filters only
  (no expression text from the caller).

```yaml
entities:
  Deal:
    fields:
      currency: { type: enum, values: [MYR, SGD], default: MYR }
      estimated_value: { type: money, currency: currency }   # new: money names its currency field
      closed_at: { type: datetime }                           # set by the WON and LOST moves
views:
  pipeline_by_stage:
    label: Pipeline by stage
    description: Open deals by status; LOST and NOT_A_DEAL left out.
    on: Deal
    where: "!(status in ['LOST', 'NOT_A_DEAL'])"
    group_by: [status, currency]
    measures: { deals: "count()", value: "sum(estimated_value)" }
  won_lost_by_month:
    on: Deal
    where: "status in ['WON', 'LOST']"
    date: closed_at                     # caller may pass from / to on this field
    filters: [owner, customer]          # caller may pass exact values for these
    group_by: ["month(closed_at)", status, currency]
    measures: { deals: "count()", value: "sum(estimated_value)" }
```

## The language (v1)
- `where`: an ordinary expression over the entity's own fields (stored or computed);
  no `link.field` paths in v1. A record counts only when `where` is exactly true.
- `group_by`: own fields, or the buckets `month(f)` (`2026-12`) and `day(f)`
  (`2026-12-05`) of a date or datetime field, in `app.timezone`. A ref field groups by
  the record and shows its label (labels checked per record, as lists do). An empty
  value is its own group. Months with nothing are not listed; the result says the
  from/to applied, so a missing month reads as zero, not missing data.
- `measures`: `count()` and `sum(f)` only. Sums skip empty values; each measure also
  reports how many records had none ("RM X across 28 deals, 3 without a value").
  Money is summed in cents and rounded to 2 places, the same way rollups sum.
- Money: a money field may name its currency field (`currency: currency`). A sum of it
  must group by that field or pin it in `where`, checked when the contract is checked.
- `sort` (group or measure, `-` descending), `limit` (default 100). If groups are cut,
  the result says `truncated: true` and `groups_total`.
- Caller filters: `date: f` lets the caller pass `from`/`to`; `filters: [..]` lets them
  pass exact values. All values are bound, never written into an expression.

## `summarize` (ad-hoc, MCP and REST)
`{entity, filters: [{field, op: eq|in|from|to|is_null, value}], group_by, measures, sort, limit}`
on the entity's own readable fields, `month`/`day` buckets, `count`/`sum`. A hidden
or unknown field gets the same "not a field" error. The same filter shape is added to
lists (`from`/`to` on date and datetime fields, `in`), so every summary row comes with
the list filter that shows the records behind it, and the two always agree.

## Access
- Rows: a new `listing::rows_for` inside a read snapshot. `access::read_sql` narrows
  (with the date/filter values as a SQL prefilter on indexed fields), and
  `access::readable` is the authority. Computed fields and rollups are worked out only
  for what the view uses, and only for rows that pass the stored-field part first.
- The 20,000 cap counts rows after access and prefilter. Past it: refused with "narrow
  it with from/to", never cut short.
- A view whose `where`, `group_by`, `date` or `filters` use a field the person may not
  read is withheld entirely, and its definition is removed from the contract they are
  served (`contract_for_unmarked`, using `hidden_paths`). A measure over a hidden field
  is left out; if the view sorts and limits by it, the view is withheld (another "top
  20" would look right and be wrong).
- Change review reports, per role, which views and measures each role gets, as an
  access change.

## Results are self-describing
`{ name, label, description, where, filters_applied, timezone, as_of, rows, records,
measures: [{name, field, empty}], truncated, groups_total }`, each row with its list
filter. `describe_app` lists the views. The skill tells AI clients: use a named view
when one matches and say its definition; never add currencies together; use
`summarize` only when no view fits.

## Tests
- Per role, a view's rows are recomputed in the test from the unfiltered reference list.
- Views run under the reference strategy and the corrupt-access strategy.
- A fixed clock at +08:00 checks a month boundary.
- Contract test cases can run a view as a role (`as:`) and assert its rows.

## Example views for a CRM
1. Pipeline by stage.
2. Won and lost by month (`closed_at`).
3. Quotations issued by month (count, total with tax, per currency).
4. Unpaid and overdue invoices by customer (`kind in ['INVOICE', 'DEBIT_NOTE']`).

## Order
Each core step updates the type guide in the same commit (owner, 2026-12-05): SKILL.md
"Field types"/"Field options" for the money `currency:` option and a Views section, and
the matching parts of spec.md (type table, §4.12).

1. Contract: Deal `currency`, `closed_at`; money `currency:` option.
2. Core: `rows_for`, list range/`in` filters, views and `summarize`, REST, MCP,
   contract filtering, change review, tests, skill.
3. Then (v1.1) a plain Summaries page, each row linking to its filtered list.

## Not in v1
`avg/min/max`, `week/year`, a CLI command, `link.field` paths, free-text `where` from
callers, a mail view, charts, grouping inside SQL (in memory first; moved to SQL only
if a measured view is slow).
