# Lists: implementation plan

Status: plan, not implemented. Written to be implemented commit by commit
(section G) and reviewed against. Every rule here is a decision; where the
text says "must", a reviewer should reject code that does otherwise.

Scope: the generic engine (`engine/`). Nothing in this plan, its tests or its
benchmark may name or copy an app built on Keelson. The measurements in §0
were taken on a private copy of a real app's database; they are only the
motivation.

## 0. What was measured, and what the code does today

### 0.1 Measurements (release build 0.0.8, SQLite, one client, on a copy of a real database)

| Request | Time | Size |
|---|---|---|
| List of an entity with 6 rollups and ~25 lookups, `limit=20&labels=1`, 56 rows | 29 to 31 ms | 82.5 KB (about 4 KB per record) |
| Same, `sort=-number` | 28 to 32 ms | 106 KB |
| One of those records (`GET /records/E/<id>`) | 1.6 ms | 2.2 KB |
| Its lines (`limit=20`, child entity whose `rate` looks up its parent's computed values) | 10.7 ms | 15 KB |

The list already works out computed values for the returned page only
(`needs_computed`, `all_first` in `handle`). The 30 ms is 20 rows times about
1.5 ms of per-row work: each of the 6 rollups reads the children with its own
query (`Loader::children`, one query per parent), and works out every child
again (rollups, links, computed) for every rollup. The child reads its
parent's computed values through a link, which works out the parent's rollups
again one level deeper, up to `lookups::MAX_DEPTH` (3). Linked records are
read one `get_one` per id.

At 100,000 rows the cost is the full read: every request reads every row of
the entity (`SELECT ... FROM "E" ORDER BY created_at, rowid`), parses each
`data` JSON, checks access, and pages in memory (see `docs/performance.md`).

### 0.2 SQL plans checked before writing this (scratch databases, 100,000 rows, 3 KB `data` each)

SQLite 3.51 (the bundled `rusqlite` is newer than 3.45; same planner rules):

| Query | Plan | Time |
|---|---|---|
| `ORDER BY json_extract(data,'$."n"') DESC, created_at, rowid LIMIT 20` with only an index on the expression | `SCAN E` + `USE TEMP B-TREE FOR ORDER BY` | 156 to 222 ms |
| same with index `(expr DESC, created_at)` | `SCAN E USING INDEX ..._d` | 1 ms, also at `OFFSET 50000` |
| ascending, index `(expr, created_at)`, with `rowid` as last ORDER BY term | `SCAN E USING INDEX ..._a` | < 1 ms |
| `COUNT(*) WHERE created_at IS NOT NULL AND updated_at IS NOT NULL` with index `(created_at, updated_at)` | covering index | 1.5 ms (58 ms without it) |
| default page `ORDER BY created_at, rowid LIMIT 25 OFFSET 99000` with that index | index + temp b-tree for last term | 16 ms |
| kind guard `WHERE (CASE WHEN json_type(...) NOT IN ('text','null') THEN 1 END) = 1 LIMIT 1` with an index on that CASE | `SEARCH ... USING COVERING INDEX` | < 1 ms |
| `WHERE json_extract(data,'$."ref"') IN (SELECT id FROM "T" WHERE json_extract(data,'$."f"') = ?)` | index on both sides | < 1 ms |
| `data LIKE '%n4321%' ESCAPE '\'` | full scan | 148 ms |

PostgreSQL 16:

| Query | Plan | Time |
|---|---|---|
| `ORDER BY (data::jsonb ->> 'n') COLLATE "C" DESC, created_at, id LIMIT 20`, index `((data::jsonb ->> 'n') COLLATE "C" DESC, created_at, id)` | Index Scan | 0.3 ms; 76 ms at `OFFSET 50000` |
| numeric key `(CASE WHEN jsonb_typeof(data::jsonb -> 'amt') = 'number' THEN (data::jsonb ->> 'amt')::float8 END)` with index `(key, created_at, id)` | Index Scan | 0.3 ms |
| kind guard as a *partial* index `... WHERE jsonb_typeof(...) NOT IN (...)` | **Seq Scan** (planner ignores it) | 91 ms |
| kind guard as a full index on the CASE expression, query `= 1 LIMIT 1` | Index Scan | 0.1 ms |
| `COUNT(*)` whole table | parallel seq scan | 12 ms |
| `data ILIKE '%n4321%'` | seq scan | 865 ms |

These shaped the decisions below (composite sort indexes in both directions,
the kind guard as a full CASE-expression index, no reliance on `NULLS LAST`).

### 0.3 Today's list semantics (the reference)

The reference is the current code path of `GET /api/v1/records/{E}` in
`crates/keelson-core/src/lib.rs` (`handle`, `query_page`, `needs_computed`,
`labels_flag`), **minus the SQL pre-filter on text-like fields** (see D3).
Precisely:

1. `labels` is taken out of the query (`labels_flag`).
2. All rows are read: `SELECT id, version, created_at, updated_at, data FROM "E" ORDER BY created_at, rowid` (PostgreSQL: `created_at, id`, in the database's default collation). A row whose `created_at` or `updated_at` is NULL fails `record()` and is silently skipped.
3. If any query key (any `k` of `k=v`, including `q`, `sort` ...) names a field hidden from the caller (`access::hidden`): 400 `unknown_filter` "cannot filter on `k`: it is not a field".
4. `access::readable` keeps the rows the caller may read (links batched).
5. Each row: `visible` (declared fields and meta only), `access::strip` (hidden removed). If `needs_computed` (a non-empty `q` and the entity has computed fields; or a sort or filter naming a computed field), every row is first worked out (`finish`: rollups, links, computed) before step 6; otherwise only the returned page is, after step 6.
6. `query_page`, pairs in query order: `q` keeps rows where any key except `version` has a string value whose Unicode `to_lowercase()` contains the trimmed, lowercased needle, or a number whose `to_string()` contains it (several `q` are ANDed); `limit`/`offset` must parse as `usize` (400 `bad_request`); `sort` must be declared and not a file field (400 `unknown_sort`); every other key must be declared and not a file field (400 `unknown_filter`) and filters by: string value equal to `v`; null or missing when `v` is empty; any other value whose JSON text (`to_string()`) equals `v`. A datetime field's `v` is first normalised to UTC (`filter_value`). The last `sort`/`limit`/`offset` wins.
7. Sort: stable sort over the order of step 2; null or missing last in both directions; two numbers by `f64` value; otherwise compared as text (the string, or the JSON text of other values); descending reverses that comparison but not the "missing last" rule nor the order of ties.
8. `total` = rows after filters; page = `skip(offset).take(limit)`; `next_offset` only when `limit` was given and more rows follow.
9. `_labels` (if asked) from the page items (`labels::for_items`).

Note that a sort on a hidden field sorts on nothing (every value missing):
the result is the order of step 2. Note also that stored records carry stale
copies of their computed values (`rules()` returns the worked-out record and
`write_record` stores it), so `data` contains computed keys.

## 1. Goals and non-goals

Goals: (A) `fields=` projection; (B) filtering, ordering, paging and counting
in SQL where results are provably identical to §0.3; (C) computed values and
rollups worked out for the page only and in batches; (D) a UI that asks only
for what it shows and loads pickers when used; (E) a repeatable benchmark at
100,000 records on SQLite and PostgreSQL; (F) security rules stated and
tested; (G) ordered commits and tests.

Non-goals (stay slow, are measured, have no target): `q` on an entity with a
computed field the caller can see; sort or filter on a computed field; an
access rule that the translator in B.6 cannot express; filters whose value
looks like a number, list or object. These keep today's in-memory path,
narrowed by SQL where it is exact to do so.

## 2. Key decisions

| # | Decision |
|---|---|
| D1 | Every list runs in one of two modes. **Mode E** (exact): SQL does filtering, access, order, `LIMIT`/`OFFSET` and `COUNT`. **Mode N** (narrowed): SQL only drops rows that provably cannot be in the result and returns the rest in the reference order; the reference pipeline (§0.3 steps 3 to 9) runs on them. Mode E only when *every* clause is exact; otherwise Mode N. Totals and pages are always computed by exactly one of the two, never mixed. |
| D2 | The reference pipeline stays in the code permanently, as the Mode N engine, as the fallback, and as the oracle of a differential test that compares old and new on random data on both databases. |
| D3 | The current SQL pre-filter for text-like fields (`json_extract(...) = v`) is removed: it is not a superset (a number stored in a text field, after a type change or an import, matches `?f=5` in memory but not in SQL). This is the one intended behaviour change: such rows are now found, as the documented rule says. |
| D4 | `q` keeps its exact current meaning (any visible value, Unicode lowercase, includes `id` and timestamps and computed values). It is not narrowed to `searchable` fields. SQL can only narrow it (a superset `LIKE` on the raw `data` text), and only when no computed field is visible to the caller. A search is therefore always Mode N. |
| D5 | Sort is pushed to SQL only for stored fields that have the new sort indexes (§B.4: indexed text-like, date, datetime, enum, number, money fields) and only when a per-request index lookup ("kind guard") proves that every stored value of that field is of the one JSON kind the comparator orders like SQL. Otherwise Mode N. Mixed kinds (left by a type change or an import) therefore keep today's order exactly. |
| D6 | Null-last ordering is done with two SQL segments (non-null, then null), not `NULLS LAST`, so that the indexes serve it. |
| D7 | Access `where` rules are translated to SQL only for a small grammar (equality of a stored field, or a field read through up to 3 links, with `user.name` or a non-empty text literal; `&&`, `||`; sub-expressions that read only `user` are folded). Anything else is untranslatable and the list is Mode N with the in-memory check. Mode E always re-checks the page rows in Rust; any disagreement answers the request from the reference instead. |
| D8 | `fields=a,b` is a reserved query word like `labels`: values are output projection only (never filters), `id`/`version`/`created_at`/`updated_at` always come back, unknown and hidden names give the same 400, an empty list is a 400. Computed values are worked out for the dependency closure of what is returned, filtered, sorted or searched, plus the label template. `_labels` is built from the record before projection and names only records pointed at by requested `ref` fields. |
| D9 | Rollups for a page: one query per (child entity, `via`) per chunk of 100 parents; each child is worked out once per parent and reused by every rollup over it; linked records are pre-read with `IN` queries a link at a time. Child order is fixed (`rowid`; PostgreSQL `created_at, id`), so sums add in the same order as before on SQLite. |
| D10 | New indexes are named `kx_<Entity>_<field>~a`, `~d`, `~k` and `kx_<Entity>_~base`. `~` cannot appear in a field name, so they never collide with `kx_<Entity>_<field>`. On PostgreSQL a name over 63 bytes uses a 16-hex FNV-1a hash of the field name instead of the field name. |
| D11 | MCP `list_records` sends its filters, `limit`, `offset`, `labels` and `fields` to the REST list when its typed filter means the same thing as the REST filter (rules in §MCP); otherwise its current read-everything path stays. |
| D12 | The UI never loads a picker's records or `/people` until the control is focused, asks lists for their columns only (`fields=`), and loads the full record before any edit form opens (lines included), so a projected row can never be saved over a full one. |
| D13 | No new dependencies. Random tests use a small SplitMix64 in test code. PostgreSQL tests run only when `KEELSON_TEST_PG_URL` is set. |

## 3. Module layout

New file `crates/keelson-core/src/listing.rs` (`pub mod listing;` in `lib.rs`). It owns parsing, mode choice, SQL building, the reference pipeline and projection. `handle` calls `listing::list` for `GET /records/{E}` and `listing::get_one_shown` for `GET /records/{E}/{id}`. New SQL fragments that also define indexes live in `db.rs` (one builder used by both the index DDL and the queries, so the expressions are identical character for character). Batching lives in `lookups.rs` (`Loader`) and `lib.rs` (`rollups_at`). Access translation lives in `access.rs`.

Public API of `listing.rs`:

```rust
pub struct ListQuery {
    pub filters: Vec<(String, String)>, // key, value (pct-decoded; datetime values normalised), in query order
    pub needles: Vec<String>,           // each `q`, trimmed and lowercased, empty ones dropped
    pub sort: Option<(String, bool)>,   // field, descending; None also when the field is hidden from the caller
    pub limit: Option<usize>,
    pub offset: usize,
    pub fields: Option<BTreeSet<String>>,
    pub labels: bool,
}
/// Parses and validates exactly as §0.3 steps 1, 3 and 6 do, in that order,
/// then validates `fields` (D8). Never touches the database.
pub fn parse(contract: &Value, edef: &Value, actor: &Actor, query: &str) -> Result<ListQuery, ApiErr>;
/// The list endpoint: Mode E when possible, else Mode N.
pub fn list(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr>;
/// The oracle: Mode N with no narrowing (all rows). Same output shape.
pub fn reference(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr>;
/// GET one record with `fields` and `labels` (§A.4).
pub fn get_one_shown(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, rec: Value, query: &str) -> Result<Value, ApiErr>;
/// Test hook (thread-local, not reachable from HTTP): force a strategy.
#[cfg(feature = "test-hooks")]
pub fn set_strategy(s: Strategy); // Auto (default) | Reference | CorruptAccess
```

`Strategy::CorruptAccess` makes the access translator return `1 = 1` for any
non-`All` plan (used only by test T30 to prove the page re-check). The hook
exists only with a new `keelson-core` feature `test-hooks` (empty
`[features] test-hooks = []`), turned on for tests by the `keelson` crate's
`[dev-dependencies] keelson-core = { path = "../keelson-core", features = ["test-hooks"] }`;
release builds do not contain it.

Callers of what changes: `apply_query`, `query_page`, `needs_computed`,
`filter_value` and `TEXT_LIKE` in `lib.rs` are used only inside `lib.rs`
(its `handle` and its unit tests); `labels.rs` has its own private
`TEXT_LIKE`. They stay `pub` and unchanged in meaning; `listing.rs` calls them.
Commit 1 re-checks this with a grep and lists any other caller in its message.

## A. `fields=`

### A.1 Parsing

- `fields` is taken out of the query like `labels` (`fields_param(query) -> (rest, Option<Vec<String>>)`), before `needs_computed` and `query_page` see it. Several `fields` parameters are joined (union). The value is pct-decoded and split on `,`; each name is trimmed; empty names are ignored.
- If `fields` was given and no name remains: 400 `bad_request`, message "fields must name at least one field", field `fields`.
- Each name must satisfy `declared(edef, name)` (stored field, computed field, or one of `id`, `version`, `created_at`, `updated_at`) and must not be in `access::hidden(contract, edef, actor)`. Otherwise 400 `unknown_field`, message "cannot return `<name>`: it is not a field", field `fields`. Hidden and unknown give the same status, code and message shape (no existence leak).
- `fields` is validated after every existing validation (§0.3 steps 3 and 6), so an existing bad query keeps its existing error.
- An entity that has a field called `fields` can no longer be filtered on it (as with `labels`). Document it; no contract error.

### A.2 Output

- Items keep exactly: `id`, `version`, `created_at`, `updated_at`, and each requested name present in the record after `visible` and `strip`. A requested stored field with no stored value is absent, as today. Key order follows the record (no reordering).
- Without `fields`, output is byte-for-byte what it is today (apart from D3).
- `fields` never affects filtering, search, sort, `total` or `next_offset`: `q` still searches every visible value.

### A.3 Computed values worked out

`computed_closure(edef, seeds) -> (BTreeSet<String>, bool /* reads links */)` in `listing.rs`:

- Seeds: requested computed names; computed names used in a filter or the sort; every computed name when there is a non-empty `q`; the label template's fields (`labels::fields_of(template)`) when `labels` is on. Without `fields`, the closure is every computed field (today's behaviour).
- Closure: repeat until no change: for each computed name in the set with an `expr`, parse it (`keelson_expr::parse`) and add every path's first segment that is a computed name. A rollup computed field is a leaf on this side.
- "Reads links": true when any expression in the set has a path of 2 or more segments whose first segment is a `ref` field (`lookups::ref_target`).
- Working out a record for a closure `S`: `rollups_at` only for rollup names in `S` (new parameter `only: Option<&BTreeSet<String>>`); `loader.attach(...)` only if "reads links"; then `keelson_engine::Computed::compile_only(edef, &S)` (new: same as `compile` but keeps only names in `S`, in declared order) `.apply(...)`.
- Why this is identical: `Computed::apply` evaluates in declared order over bindings that start from the stored record (stale stored computed values included). An expression in `S` reads only stored fields and names in `S`, and every name in `S` is evaluated at the same position as in the full run, so each value is the same. Names outside `S` are never returned (projection removes their stale stored copies).

### A.4 One record

`GET /records/{E}/{id}?fields=...&labels=1`: same parsing rules (only `fields` and `labels` are read; other parameters stay ignored as today); the record is worked out for the closure of (requested ∪ label fields); projected as A.2; `_labels` as A.5. POST, PATCH and PUT responses are unchanged (always full).

### A.5 `_labels` with `fields`

`labels::for_items` gains `only_refs: Option<&BTreeSet<String>>`. Own labels are computed from the page items **before** projection (the template may use fields that were not requested). Records pointed at are named only through `ref` fields in `only_refs` (the requested `ref` fields). Without `fields`, `only_refs` is `None` (today's behaviour).

## B. Filtering, search, sort, paging and counting in SQL

### B.1 Classifying the request

After `parse`, each clause is classified. `E(f)` below is `db.data_field(f)` (the existing expression that the existing `kx_<E>_<f>` index is built on).

**Filters** `(k, v)` (value already normalised by `filter_value`):

| Case | Class | SQL |
|---|---|---|
| `k` is `id`, `created_at` or `updated_at` | Exact | `"k" = ?n` |
| `k` is `version` | Exact | `CAST(version AS TEXT) = ?n` |
| `k` computed | Rust only (and needs computed) | none |
| `k` stored, `v` empty | Exact | `(E(k) IS NULL OR E(k) = '')` |
| `k` stored, `v` is `true` or `false` | Exact | SQLite: `(E(k) = ?n OR json_type(data, '$."k"') = ?n)`; PostgreSQL: `E(k) = ?n` |
| `k` stored, `v` plain | Exact | `E(k) = ?n` |
| `k` stored, anything else | Rust only | none |

"Plain": `serde_json::from_str::<Value>(v)` is an error, or is `Ok(String)` or `Ok(Null)`. Why exact: a non-string value matches in memory only if its JSON text equals `v`, and that JSON text always parses as a number, boolean, list or object, so a plain `v` can only be matched by a string value; SQLite's `json_extract` returns a number for a number (never equal to a text parameter) and JSON text for a list or object (which parses, so cannot equal a plain `v`); PostgreSQL's `->>` returns text that parses as JSON for every non-string kind. `"true"`/`"false"`: in memory, the string `"true"` and the boolean `true` both match; the SQL above matches exactly those on each database. Empty `v`: SQL NULL is both JSON null and a missing key on both databases.

**Search** (each needle `n`): Superset when `needs_computed_for(edef, query, hide)` is false (no computed field outside `hide`; when every computed field is hidden the result is the same either way, because hidden values are stripped before the search) and every char of `n` is in `0x20..=0x7E` and is not `"` or `\`. Pattern: `%` + for each char: `%`→`\%`, `_`→`\_`, `k` or `i`→`_`, else the char + `%`. SQL: SQLite `(data LIKE ?n ESCAPE '\' OR id LIKE ?n ESCAPE '\' OR created_at LIKE ?n ESCAPE '\' OR updated_at LIKE ?n ESCAPE '\')`; PostgreSQL the same with `ILIKE`. Otherwise Rust only. Why a superset: a needle of printable ASCII without `"` and `\` appears verbatim in the JSON text of any string containing it (Keelson writes `data` with `serde_json`, which escapes only `"`, `\` and control characters) and of any number whose text contains it; `LIKE`/`ILIKE` fold ASCII case on both databases; the only non-ASCII characters whose Unicode lowercase contains an ASCII letter are U+212A (Kelvin sign, to `k`) and U+0130 (to `i` + U+0307), which `_` matches (one character on both databases); in a Turkish-collation PostgreSQL `I` does not fold to `i`, which `_` also covers. Extra matches (keys, hidden fields, stale stored computed values, removed fields) are removed by the Rust re-check. A search is always Mode N.

Premise checked: every writer of an entity's `data` column stores `serde_json::Value::to_string()` (compact, no `\/` or `\uXXXX` escapes for printable characters, numbers as `serde_json` prints them): `write_record` in `lib.rs` (insert and update) and `import.rs` (insert and update); nothing else writes `data` (the migration tool produces JSONL for `keelson import`). A database whose `data` was written by other software is outside this guarantee; `architecture.md` says so. The claim that only U+212A and U+0130 lowercase to text containing ASCII was checked against Unicode data and is pinned by test T3b over every `char`, so a future Unicode version that adds one fails the build instead of a search.

**Sort** `(f, desc)` (a hidden `f` was already turned into "no sort" by `parse`, which equals today's result):

| Case | Class |
|---|---|
| none | Exact: base order |
| `id`, `created_at`, `updated_at` | Exact: text key |
| `version` | Exact: number key |
| stored, in `sortable_fields(edef)` (B.4) | Guarded (kind `Text` for text, email, phone, url, enum, date, datetime; `Number` for number, money) |
| computed | Rust only (and needs computed) |
| any other stored field (ref, user, bool, not indexed) | Rust only |

**Access**: `access::read_sql(db, contract, edef, actor) -> AccessSql` (B.6): `All`, `Pred(sql, binds)` or `Untranslatable`.

**Mode E** iff: access is `All` or `Pred`; every filter is Exact; there is no needle; sort is Exact, or Guarded and the guard passes; and `needs_computed(edef, query)` is false. Otherwise **Mode N**.

### B.2 Mode N (narrowed reference)

SQL: `SELECT id, version, created_at, updated_at, data FROM "E" WHERE <W> ORDER BY created_at, <ord>` where `<ord>` is `rowid` (SQLite) or `id` (PostgreSQL) and `<W>` is the conjunction of: every Exact filter predicate, the access `Pred` if there is one, every Superset search predicate (or `1 = 1` when there are none). Then §0.3 steps 3 to 9 exactly as today (the hidden-key check has already happened in `parse`; `access::readable` always runs, also after a `Pred`; `query_page` re-applies every filter and the search, so Exact and Superset predicates are both safe). `reference()` is Mode N with `<W>` = `1 = 1`.

Mode N's `finish` uses the batching of section C: before working out the rows (the page, or every row when computed values are needed first), call `Loader::know_stored` for each row, `Loader::prefetch_rollups` and `Loader::prefetch_links` for the rows' ids.

### B.3 Mode E (exact)

Let `B` = `created_at IS NOT NULL AND updated_at IS NOT NULL` (the reference skips those rows), `W` the conjunction of every filter predicate and the access `Pred`, `L` the limit (`LIMIT -1` on SQLite, no `LIMIT` on PostgreSQL when absent; values above `i64::MAX` clamp to it) and `O` the offset. Parameters are bound, never spliced; field names come only from the contract (already restricted to `[A-Za-z0-9_]`) and go through `db.data_field`-style builders that also strip anything else.

0. **One snapshot.** Steps 1 to 4 run inside `db.read_snapshot(|| ...)`, so the guard, the count and both segments see the same data even though reads run in parallel with writes. New: `Backend::begin_read()` (default: does nothing) and `Db::read_snapshot(f)` (calls `begin_read`, runs `f`, then `commit`, or `rollback` on error; joins a running transaction like `transaction` does). SQLite: `BEGIN DEFERRED` (in WAL mode the first read fixes the snapshot for the whole transaction, and it takes no write lock, unlike the `BEGIN IMMEDIATE` that `begin` uses). PostgreSQL: `BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY`. The Cloudflare Worker keeps the default: a Durable Object answers one request at a time, so nothing writes in between. Mode N is a single query and needs none.
1. If sort is Guarded: run `SELECT 1 FROM "E" WHERE <offkind(f)> = 1 LIMIT 1`. A row found: switch to Mode N.
2. `total` = `SELECT COUNT(*) FROM "E" WHERE B AND W`.
3. Page rows (`SELECT id, version, created_at, updated_at, data FROM "E" WHERE B AND W ... `):
   - no sort: `ORDER BY created_at, <ord> LIMIT ?L OFFSET ?O`.
   - text meta key `c`: SQLite `ORDER BY "c" [DESC], created_at, rowid`; PostgreSQL `ORDER BY "c" COLLATE "C" [DESC], created_at, id`.
   - `version`: `ORDER BY version [DESC], created_at, <ord>`.
   - Guarded key `K` (B.4): segment N: `... AND K IS NOT NULL ORDER BY K [DESC], created_at, <ord> LIMIT ?L OFFSET ?O` → `r` rows. If `L` is present and `r == L`, the page is those rows. Otherwise (no `L`, or `r < L`) the page continues into the null rows: let `nn` be the number of non-null matching rows: `nn = O + r` when `r > 0`, else `nn = total - (SELECT COUNT(*) FROM "E" WHERE B AND W AND K IS NULL)`. Segment Z: `... AND K IS NULL ORDER BY created_at, <ord> LIMIT ?(L - r) OFFSET ?(O.saturating_sub(nn))` (no `LIMIT` when `L` is absent). Page = segment N rows, then segment Z rows.
4. Rows → `record()`; `access::readable` on the page rows (one batched check). If it drops any row: `eprintln!("keelson: list of {E}: SQL and access rules disagreed; answered from the full check")` and return `reference(...)` for the whole request.
5. `visible`, `strip`, work out the page (C, closure A.3), `_labels` (A.5), project (A.2).
6. `next_offset` = `O + page.len()` when `L` was given and that is below `total`.

Why the order is the reference order: the reference sorts stably over `created_at, <ord>`, so ties keep that order in both directions, which the SQL writes out. With the guard passed, every non-null value is a string (`Text`) or a number (`Number`); the comparator then compares strings byte-wise, which is SQLite's `BINARY` and PostgreSQL's `COLLATE "C"`, and numbers as `f64`, which is `CAST(... AS REAL)` / `::float8` of the text `serde_json` wrote. Null and missing are SQL NULL for both keys and come last in both directions by construction. An empty string is a value (not null) in both.

### B.4 Expressions and indexes

`sortable_fields(edef)` = the fields of `indexed_fields(edef)` whose type is text, email, phone, url, enum, date, datetime (kind `Text`) or number, money (kind `Number`). (Refs, users, booleans and files are excluded.) Apps mark the columns people sort by with `index: true`; document that in `docs/spec.md`/`SKILL.md` where `index: true` is described.

Builders on `Db` (used for both DDL and queries):

| Builder | SQLite | PostgreSQL |
|---|---|---|
| `sort_key(f, Text)` | `json_extract(data, '$."f"')` | `(data::jsonb ->> 'f') COLLATE "C"` |
| `sort_key(f, Number)` | `(CASE WHEN json_type(data, '$."f"') IN ('integer', 'real') THEN CAST(json_extract(data, '$."f"') AS REAL) END)` | `(CASE WHEN jsonb_typeof(data::jsonb -> 'f') = 'number' THEN (data::jsonb ->> 'f')::float8 END)` |
| `offkind(f, Text)` | `(CASE WHEN json_type(data, '$."f"') NOT IN ('text', 'null') THEN 1 END)` | `(CASE WHEN jsonb_typeof(data::jsonb -> 'f') NOT IN ('string', 'null') THEN 1 END)` |
| `offkind(f, Number)` | `... NOT IN ('integer', 'real', 'null') ...` | `... NOT IN ('number', 'null') ...` |
| `order_tail()` | `created_at, rowid` | `created_at, id` |

Indexes added by `ensure_indexes` (all `CREATE INDEX IF NOT EXISTS`, all part of `want`, so the existing drop logic removes them when no longer wanted):

| Name | SQLite | PostgreSQL |
|---|---|---|
| `kx_<E>_~base` (every entity) | `(created_at, updated_at)` | `(created_at, id)` |
| `kx_<E>_<f>~a` (sortable `f`) | `(<sort_key>, created_at)` | `(<sort_key>, created_at, id)` |
| `kx_<E>_<f>~d` | `(<sort_key> DESC, created_at)` | `(<sort_key> DESC, created_at, id)` |
| `kx_<E>_<f>~k` | `(<offkind>)` | `(<offkind>)` |

The existing `kx_<E>_<f>` (equality, default collation) and unique-key indexes are unchanged. Names: `format!("kx_{}_{}~{}", ent, f, s)`; on PostgreSQL, if that is longer than 63 bytes, `format!("kx_{}_{:016x}~{}", ent, fnv1a64(f), s)` (FNV-1a 64-bit, offset basis `0xcbf29ce484222325`, prime `0x100000001b3`); if still too long, keep the existing `fit` truncation. A missing index (creation failed, logged as today) only makes the same query slower; results do not depend on indexes. Note in release notes: the first start after upgrading builds these indexes (seconds per 100,000 rows).

The Cloudflare Worker uses the SQLite builders; Durable Object SQLite supports `json_type`, expression indexes and `DESC` index columns.

### B.5 Interplay with computed values

`needs_computed` keeps its meaning and decides Mode N's `all_first` exactly as today, with one refinement that does not change results: `needs_computed_for(edef, query, hide)` ignores computed fields in `hide` for `q` (stripped before the search either way) and ignores a sort on a hidden field (already removed by `parse`).

### B.6 Access rules in SQL

`access::read_sql(db, contract, edef, actor) -> AccessSql` mirrors `plan_for(..., "read")`:

- `actor.all_data`, no `access` list, or any granting rule without `where` → `All`.
- Granting rules with `where`: conditions = the `where`s that parse (others never grant, as today). No condition → `Pred("1 = 0")`. Otherwise `Pred` = `(T(c1)) OR (T(c2)) ...`; if any `T(ci)` is untranslatable → `Untranslatable` (dropping a condition would undercount).

`T(e)`:

- `Bin("||", l, r)` → `(T(l) OR T(r))`; `Bin("&&", l, r)` → `(T(l) AND T(r))`.
- An expression all of whose paths start with `user` (or that has no paths): evaluate it now with the bindings `can_with` uses, built for an empty record: `let mut b = keelson_engine::bindings(edef, &json!({}))`, then remove `LINKS_KEY` and insert `"user" = user_value(actor, &mine)`. This binds the clock the same way, so `today()`, `now()` and the other date functions fold to the value the per-row check would see in this request. `Ok(Bool(true))` → `1 = 1`; `Ok(Bool(false))` or `Ok(Null)` → `1 = 0`; anything else (other value or error) → untranslatable. Folding null to false is exact here because the grammar has no negation and access grants only on an exact `true`.
- `Bin("==", P, R)` or `Bin("==", R, P)` where `R` is a non-empty string literal, or the path `user.name` with a non-empty `actor.name` (bound as a parameter); and `P` is a path not starting with `user`:
  - `P = [f]`, `f` a stored field of `edef` (not computed): SQLite `(json_type(data, '$."f"') = 'text' AND json_extract(data, '$."f"') = ?n)`; PostgreSQL `(jsonb_typeof(data::jsonb -> 'f') = 'string' AND (data::jsonb ->> 'f') = ?n)`. `P = [id|created_at|updated_at]`: `"col" = ?n`.
  - `P = [r1, ..., rk, f]`, `1 <= k <= lookups::MAX_HOPS`, each `ri` a `ref` of the entity reached so far (`lookups::ref_target`) to an entity that exists, `f` a stored (not computed) field of the last one: nest `(<text-kind check on ri> AND <E(ri)> IN (SELECT id FROM "Ti" WHERE <next>))`, innermost the `P = [f]` form against `"Tk"`.
  - anything else (`!=`, `<`, `in`, functions, a number literal, an empty literal, `version`, a computed field, more hops) → untranslatable.

Why exact: `==` with a string operand is true only for an equal string (`equal()` compares as numbers only when both are numbers). Own fields: `bindings` turns a missing text field into `""`, never equal to a non-empty string; the kind check excludes numbers and the JSON text of lists. Links (`Links::for_record`): a link is followed only when its value is a non-empty string and the record exists; a missing record reads null; the `IN (SELECT id ...)` with the kind check matches exactly those. A database failure fails the whole query (closed), as a failed link read denies today.

### B.7 What stays as it is

`labels::for_items`, `search.rs` (global search), the audit log list, and writes are not changed by B.

## C. Computed values and rollups

C1. `Loader::prefetch_children(&self, ent, via, parents: &[String])`: for parents not already in `kids`, in chunks of 100: SQLite `SELECT id, data, <E(via)> FROM "ent" WHERE <E(via)> IN (?1, ...) ORDER BY rowid`; PostgreSQL `... ORDER BY created_at, id`. Group by the third column; insert `kids[(ent, via, parent)]` for every parent of the chunk (an empty list when none). Rows whose `data` does not parse are skipped, as today. `Loader::children` gets the same `ORDER BY` (on SQLite this is the order it already returned, through the index on `via`; on PostgreSQL the order was unspecified and is now fixed).

C2. `Loader::prefetch_rollups(&self, ent, edef, ids: &[String], only: Option<&BTreeSet<String>>, depth)`: for each rollup computed field of `edef` (in `only` if given): `prefetch_children(child, via, ids)`; then, if `depth + 1 < ROLLUP_DEPTH` and the child entity has rollups, recurse with the ids of all children found. Also `prefetch_links(child, cdef, &children, ...)` for the children (C4).

C3. Each child worked out once. In `rollups_at`, group the parent's rollups (those in `only`) by `(child, via)`. For each group, read the children once; for each child, take from a new loader memo `worked: RefCell<HashMap<(String /*child*/, String /*cid*/, usize /*depth*/, usize /*link_depth*/, String /*filters key*/), Value>>` or compute: `rollups_at(child, depth + 1)` if `depth < ROLLUP_DEPTH`; if `link_depth < MAX_DEPTH`, `loader.attach_for_all(child, cdef, &mut c, link_depth, &filters)` where `filters` are all the group's `where` sources (new: `attach_for` with several filters; cache key `ent + "\n" + filters.join("\n")`); then the child's computed values. Each rollup of the group then applies its own `where` and aggregate to the worked children, in child order. Identical results: the computed values do not depend on extra entries under `LINKS_KEY`, and each `where` reads only its own paths. The pending write (`Loader::with_pending`) is applied in `children()` before the memo, so it is seen consistently.

C4. `Loader::prefetch_links(&self, ent, edef, recs: &[Value])` and `Loader::know_stored(&self, ent, rec)`: compute `needed` as `attach_for` does; for each prefix, shortest first, collect target ids from `recs` (one-segment prefixes) or from the `stored` cache of the parent prefix; read the missing ones with `SELECT id, version, created_at, updated_at, data FROM "T" WHERE id IN (...)` in chunks of 100 into `stored` (`None` for ids not found). `know_stored` puts a row the list already read into `stored`, so children that look up their parent do not read it again. **`stored` holds the server's view of a record** (what `get_one` returns): `know_stored` must be given the row exactly as `record()` built it from the database, before `access::readable`, `visible` or `strip` touch it. The list code therefore calls `know_stored` on every fetched row right after `record()`, and keeps the raw rows by id (`HashMap<String, Value>`) for the prefetch calls; it never passes a caller-stripped item to the `Loader`. (Test T47.)

C5. Order of work for a page (Mode E) or for the rows to work out (Mode N): `know_stored` each fetched row (raw, as above); `prefetch_rollups(ent, edef, ids, only, 0)`; `prefetch_links(ent, edef, raw rows of those ids)`; then work out each row (closure A.3).

C7. Scope of `only`: the closure (A.3) restricts the rollups and computed values of the listed entity only (depth 0). Records reached through links or as rollup children are worked out in full, exactly as today, because their computed values are read by expressions whose needs are not tracked here.

C6. `fresh()` (one record, writes' responses) also benefits from C3 without other changes.

Pinned by query counts (`db.reads()`), never by timings (T14, T15).

## D. Built-in UI (`ui/index.html`)

D1. `listFields(ent)`: the names in `cols()` for that entity, plus on a phone the names `cardSpec(ent)` uses (`title`, `sub`, `amount`, `badge`, `pair`, and `currency` when it is used), keeping only names present in `meta.entities[ent].fields` or `.computed` (that map is already the caller's view, so a hidden column is never asked for), without `id`. `load()` adds `fields=<listFields(cur).join(',')>` (not for Audit); when the list is empty it sends `fields=id`.

D2. `linesBox`: the request adds `fields` from the line columns `cs` and `cardSpec(L, true)`. `open1(x)` first reads the full record (`GET /records/L/<id>?labels=1`, labels merged into `labs`) and opens `form` with it; on failure it shows the error in `er` and opens nothing. No code path may pass a list row to `form`.

D3. `refList(E)` asks `/records/E?labels=1&limit=200&fields=id`. The picker search asks `?q=...&limit=50&labels=1&fields=id`.

D4. `form()`: remove the loop that awaits `refList` for every ref field, and the up-front `/people` read. `refInput(E, val)`: a select with a blank option and, when `val` is set, `val` named by `lab(E, val)` (the record's `_labels` already name it); if `refs[E]` is loaded, the full options as today. Otherwise, on the first `focus` or `pointerdown`, `await refList(E)`, rebuild the options keeping the selected value, and show the search input (always created, `hidden` until then) when `refMore[E]`. User fields: the select starts with blank plus the current value (or `me.actor` for `default: current_user` on a new record); on first focus `/people` is read once (shared `people` cache) and the options rebuilt.

D5. `filterChoices()`: enum and bool unchanged. User and ref columns get a lazy choice: `[k, initialOpts, loadOpts]` where `initialOpts` is the current filter value only (named by `lab`) and `loadOpts` is an async function (people, or `refList(E)` sorted by label; when more than 200 exist, the first 200 and a final disabled option "First 200 shown"). The desktop select and `filterSheet` call `loadOpts` on first focus of the select. Opening a list therefore reads nothing but the list.

D6. The record page and read view never read picker data. `docs/ui.md` describes the lazy pickers and the `fields` lists.

## MCP

M1. `list_records` gains `fields` (`{"type": "array", "items": {"type": "string"}}`, description: "Only these fields (and id, version, created_at, updated_at); unknown or hidden names are an error"). `get_record` gains the same and sends `?fields=a,b` (names percent-encoded as `search_records` does).

M2. `list_records` is **pushed** to the REST list when every filter entry `(k, v)` is: `v` a JSON string that is non-empty and plain (B.1); `k` declared (stored, computed, or `id`, `created_at`, `updated_at`; not `version`), not hidden for the caller, not a file field; and, when `k` is a datetime field, `keelson_expr::normalize_datetime(v)` is `None` or equals `v`. The REST query is the filters, `limit` (default 50, clamped to 1..500), `offset`, `labels=1` when asked, and `fields`. The result is reshaped to today's shape: `{"total", "returned", "items", "next_offset"?, "_labels"?}`. Under these conditions the typed equality `r.get(k) == Some(v)` and the REST rule select the same rows (only strings can equal a plain non-empty string; no normalisation differs).

M3. Otherwise the current path stays (REST list without query, typed filter, paging in MCP). With `fields`, the names are first validated with `listing::check_fields` (same 400 as A.1, returned as the tool error); after filtering and paging, `_labels` (when asked) is built from the full page items with `only_refs` = the requested `ref` fields (A.5), and only then are the items projected.

## E. Benchmark

E1. Files: `scripts/list-bench.py` (standard library only, like `perf.py`) and `scripts/list-bench/contract.yaml` (a generic orders app; no real app's names):

```yaml
app: { name: listbench, title: List benchmark }
roles:
  rep: { title: Sales rep }
  wide: { title: Sales rep, wide }
entities:
  Person:
    label: name
    fields:
      name: { type: text, required: true, searchable: true }
      login: { type: text, index: true }
  Account:
    label: name
    fields:
      name: { type: text, required: true, searchable: true }
      owner: { type: ref, entity: Person }
    access:
      - { roles: [rep, wide], allow: [read] }
  Order:
    label: number
    list: [number, account, status, total, currency, issued_at]
    fields:
      number: { type: text, required: true, unique: true }
      account: { type: ref, entity: Account, required: true }
      status: { type: enum, values: [Draft, Sent, Won, Lost], default: Draft, index: true }
      currency: { type: enum, values: [MYR, SGD, USD], default: MYR }
      amount_hint: { type: money, index: true }
      issued_at: { type: datetime, index: true }
      notes: { type: text }
      terms: { type: text }
      snapshot: { type: text }
      tax_rate: { type: number, default: 8 }
    computed:
      line_count: { type: number, rollup: { entity: OrderLine, via: order, op: count } }
      subtotal: { type: money, rollup: { entity: OrderLine, via: order, op: sum, field: amount } }
      taxed: { type: money, rollup: { entity: OrderLine, via: order, op: sum, field: amount, where: "taxable == true" } }
      tax: { type: money, rollup: { entity: OrderLine, via: order, op: sum, field: tax } }
      effective_rate: { type: number, expr: "if(currency == 'MYR', coalesce(tax_rate, 0), 0)" }
      total: { type: money, expr: "round(coalesce(subtotal, 0) + coalesce(tax, 0), 2)" }
      account_name: { type: text, expr: "account.name" }
    access:
      - { roles: [rep], allow: [read], where: "account.owner.login == user.name" }
      - { roles: [wide], allow: [read], where: "account.owner.login == user.name || amount_hint > 9000" }
  OrderLine:
    fields:
      order: { type: ref, entity: Order, required: true }
      description: { type: text }
      quantity: { type: number }
      unit_price: { type: money }
      taxable: { type: bool, default: true }
    computed:
      amount: { type: money, expr: "round(quantity * unit_price, 2)" }
      # the shape that is slow today: a line reads its parent's computed value,
      # and the parent rolls the lines up
      tax: { type: money, expr: "if(taxable, round(amount * coalesce(order.effective_rate, 0) / 100, 2), 0)" }
    access:
      - { roles: [rep, wide], allow: [read], where: "order.account.owner.login == user.name" }
```

The implementer must run `keelson validate` on it in the benchmark commit and adjust only what the contract check requires. The script reads `/api/v1/meta` as each caller and builds each scenario's `fields` from the `list` names that caller can see; any response that is not 200 stops the run with the response printed.

E2. Data (generated by the script as JSONL, loaded with `keelson import`, deterministic seed 42): 50 people (`login` `rep01`..`rep49`, `wide01`), 2,000 accounts (owner round robin), 100,000 orders (account random; `number` `O-000001`...; status random; `amount_hint` random with two decimals, 5% absent; `issued_at` random datetime, 10% absent; `notes`+`terms`+`snapshot` about 3 KB), 300,000 lines (3 per order, quantity 1..10, unit price two decimals, 80% taxable). `created_at` increasing one second apart, every tenth order repeating the previous one's `created_at` (ties). API keys: `keelson key create --name admin --scope owner`, `--name rep07 --scope use --roles rep`, `--name wide01 --scope use --roles wide`.

E3. Scenarios (limit 25, `labels=1`, unless stated). Each: 20 warm-up requests, then 200 measured (5 for those marked slow), single client; S1 and S9 also with 10 clients. Report p50, p95, p99, mean bytes, rows of the result, errors.

| # | Request | Who |
|---|---|---|
| S1 | `/records/Order?limit=25&labels=1&fields=number,account,status,total,currency,issued_at` | admin |
| S2 | S1 without `fields` | admin |
| S3 | `sort=-issued_at` | admin |
| S4 | `sort=amount_hint&offset=50000` | admin |
| S5 | `status=Won&sort=-issued_at` | admin |
| S6 | `/records/OrderLine?order=<id>&limit=200&labels=1` | admin |
| S7 | `q=<5 digits>` (slow) | admin |
| S8 | `sort=-total` (slow) | admin |
| S9 | S1 | rep07 |
| S10 | `sort=-issued_at` | rep07 |
| S11 | S1 (slow) | wide01 |
| S12 | `/records/Order/<id>` and with `fields` | admin |
| S13 | `POST /records/Order` (new order, then 3 lines) | admin |
| S14 | `PATCH /records/Order/<id>` (change `notes`) | admin |

S13 and S14 measure what the new indexes cost writes (each sortable field gains three expression indexes).

E4. Before and after: build the engine at the commit before this series (`git worktree add`) and at the last commit; run both against the same imported data (SQLite: copy the database file per run; PostgreSQL: one throwaway container per run: `docker run -d --rm --name kb-pg -e POSTGRES_PASSWORD=bench -p 55432:5432 postgres:16-alpine`, `--database-url "postgres://postgres:bench@127.0.0.1:55432/postgres?sslmode=disable"`, `docker rm -f kb-pg` after). A scenario stops after 120 s and reports how many requests completed. Results go into a new dated section of `docs/performance.md` (newest first, as that file says), with the machine described.

E5. Targets (after; single client; the same machine as "before"):

| | SQLite p50 / p95 | PostgreSQL p50 / p95 |
|---|---|---|
| S1, S3, S5 (admin, Mode E) | ≤ 10 / 25 ms | ≤ 40 / 80 ms |
| S4 (deep offset) | ≤ 25 / 50 ms | ≤ 120 / 200 ms |
| S6 (lines of one order) | ≤ 10 / 20 ms | ≤ 20 / 40 ms |
| S9, S10 (rep, translated rule) | ≤ 15 / 30 ms | ≤ 50 / 100 ms |
| S12 one record | ≤ 3 / 6 ms | ≤ 6 / 12 ms |
| S1 size | ≤ 30% of S2 | same |
| S13, S14 (writes) | no more than 25% slower than before | same |

S7, S8, S11 have no target (Mode N by design); they are reported. A missed target is written into `docs/performance.md` with the reason; it does not block the correctness commits. (Informative only, not an acceptance criterion and not recorded in `engine/`: the private copy of §0.1 is expected to fall from about 30 ms to under 12 ms, and to under 20 KB with the UI's `fields`.)

## F. Security rules (each is tested)

| # | Statement | Tests |
|---|---|---|
| S1 | `fields` never returns a field the caller may not read; a hidden name and an unknown name give the same 400. | T8, T37 |
| S2 | With `fields`, items have no keys beyond `id`, `version`, `created_at`, `updated_at` and the requested readable names; without it, output equals the reference. | T7, T37 |
| S3 | A filter on a hidden field is a 400 in both modes, before any SQL runs. | T34 |
| S4 | A sort on a hidden field gives the unsorted order (no ordering leak). | T33 |
| S5 | A search that matches only hidden values returns nothing and counts nothing (SQL may narrow on hidden values; the Rust re-check decides). | T32 |
| S6 | A list never contains a record the caller may not read, and `total` counts exactly the readable matching records, for every rule shape (none, own field, one link, two links, three links, OR, folded `user` condition, untranslatable). | T28, T29, T37, T38 |
| S7 | If the SQL access predicate ever lets an unreadable row onto a page, the request is answered from the reference (the row is never sent). | T30 |
| S8 | `_labels` names only records the caller may read, and with `fields` only through requested readable `ref` fields. | T13 |
| S9 | Computed values worked out from hidden values stay hidden under `fields` (they are in `hidden`, so asking for them is S1's 400). | T8 |
| S10 | MCP `list_records` and `get_record` obey S1 to S9. | T41, T42 |
| S11 | Request values are always bound parameters; quotes, `%`, `_` and SQL text in values change nothing. | T36 |
| S12 | Access rules decide exactly as before: the existing access tests pass unchanged and the differential tests compare rule-shaped actors. | T37, T38, existing `access_links_tests` |

## G. Commits and tests

Each commit: `cargo test --workspace` passes, `scripts/smoke.py` passes, commit message follows the repository's style and carries the DCO sign-off (`git commit -s`) as `CONTRIBUTING.md` requires. Docs touched in the same commit as the behaviour. Commits 5 to 8 (new SQL) also build the Worker (`cargo build -p keelson-worker --target wasm32-unknown-unknown`) and run `scripts/worker-smoke.py` against `wrangler dev` when wrangler is available; when it is not, the commit message says the Worker was not run, and a reviewer runs it before merging.

### Commits (in this order)

1. **Lists: move the list into listing.rs** — `listing::parse`, `reference`, `list` (= `reference` for now), `get_one_shown` (no `fields` yet); `handle` calls them. Removes the text-like SQL pre-filter (D3). Tests T1, T24, T35. Docs: `architecture.md` known-limits line about the pre-filter.
2. **Lists: compare against the reference on random data** — the generator and harness (T37 to T39) with `list == reference` trivially; PostgreSQL helper. Every later commit keeps them green.
3. **Lists: fields** — A.1 to A.5 (REST), `Computed::compile_only`, `computed_closure`, `rollups_at(only)`, `labels::for_items(only_refs)`. Tests T4, T7 to T13. Docs: `openapi.rs` (`fields` parameter on list and get), `skills/keelson/SKILL.md`, `docs/architecture.md`.
4. **Lists: rollups and links read in batches** — C1 to C7. Tests T14 to T16, T47. Docs: `architecture.md` known limits (rollup and lookup lines).
5. **Lists: sort indexes** — B.4 builders and `ensure_indexes`. Tests T6, T17, T18, T46.
6. **Lists: exact pages in SQL** — `Backend::begin_read` / `Db::read_snapshot` (B.3 step 0), B.1 (filters, sort; access `All` only; search Rust only), B.3, B.2 narrowing with Exact filters. Tests T2, T19 to T23, T25 to T27, T33, T34, T36.
7. **Lists: access rules in SQL** — B.6, page re-check. Tests T5, T28 to T30.
8. **Lists: narrow search in SQL** — B.1 search. Tests T3, T3b, T31, T32.
9. **Lists: MCP fields and paging** — M1 to M3. Tests T40 to T42.
10. **Lists: lazy pickers and slim lists in the UI** — D1 to D6. Tests T43 to T45 and manual checks U1 to U4.
11. **Lists: benchmark** — E1 to E5, results in `docs/performance.md`, rewrite the "Known limits" list line in `docs/architecture.md` (lists are paged in SQL except the Mode N cases, named), release notes entry (`release-notes.json`, via the repository's release-notes skill).

### Test helpers

- `test_support::rng(seed) -> SplitMix64` (state `u64`; `next = state += 0x9E3779B97F4A7C15; z = ...` standard SplitMix64) with `below(n)`, `pick(&[T])`, `chance(p)`.
- `test_support::pg(contract: &str) -> Option<(Db, Value)>`: `None` when both `KEELSON_TEST_POSTGRES` and `KEELSON_TEST_PG_URL` are unset. Accepts a server URL or full database URL, preserves connection options, and creates an isolated database per test using the same URL builder as the migration suites. Databases are removed at test-worker teardown. Example: `KEELSON_TEST_POSTGRES='postgres://postgres:t@127.0.0.1:55433/postgres?sslmode=disable'`.
- `test_support::insert_raw(db, ent, id, created_at, updated_at, data_json)`: writes a row directly, to make kinds and timestamps that the API refuses (mixed kinds, `""` in a number field, booleans in a number field, lists, NULL timestamps, equal and non-monotonic `created_at`).
- Differential data set (`list_diff_tests.rs`): contract with roles and rule shapes: `Person {name, login(text)}`, `Account {name, owner: ref Person, region: enum}`, `Deal {title text searchable index, code text unique, stage enum index, amount money index, due date index, at datetime index, flag bool, owner text, account ref Account, secret money read:[boss], notes text, file file}`, `computed: {weighted: expr amount*2, rate: expr "if(coalesce(secret, 0) > 100, 10, 5)" (hidden from everyone but boss, because it reads `secret`), lines: rollup count over Line, line_total: rollup sum of Line.net, part_count: rollup sum of Line.parts, weighted_secret: expr secret*2, account_region: expr account.region}`, `Line {deal ref, qty number, price money, computed amount: qty*price, net: "amount + amount * coalesce(deal.rate, 0) / 100" (reads its parent's computed value), parts: rollup count over Part}`, `Part {line ref, name text}` (a rollup of a rollup); roles `boss` (no where), `own` (`owner == user.name`), `linked` (`account.owner.login == user.name`), `either` (`owner == user.name || account.region == 'North'`), `wide` (`amount > 100 || owner == user.name`, untranslatable), `folded` (`'boss' in user.roles || owner == user.name`), `dated` (`today() >= '2026-01-01' && owner == user.name`, folded with the test clock); `secret` is `read: [boss]`. Per seed: 400 deals via the API plus 40 raw rows with anomalies; values drawn from small pools so ties and duplicates are common; strings include `""`, `"Kelvin K"` (U+212A), `"İstanbul"`, `"ÉCOLE"`, `"straße"`, `"ΣΑΣ"`, `"50% off_"`, `"a\"b"`, `"back\\slash"`, emoji, ASCII case variants, `"5"`, `"true"`, `"null"`.
- Query generator: 0 to 3 filters (stored, meta, computed, hidden, unknown, file; values plain, empty, `true`/`false`, number-like, datetime written with `+08:00`), 0 to 2 `q` (pools of the strings above, digits, `k`, `i`, `%`, `_`, `   `), sort (each field, meta, computed, hidden, file, ascending or descending, or none), `limit` (absent, 0, 1, 3, 7, 1000), `offset` (absent, 0, 1, 5, 399, 10000), `fields` (absent, valid subsets, hidden, unknown, empty), `labels`.
- Comparison: `(status, body)` equal as `serde_json::Value` (map order ignored), error code and field equal for errors.

### Test list

Unit tests in `crates/keelson-core/src/listing.rs` (and `access.rs`, `db.rs`):

- **T1 `parse_reports_the_same_first_error_as_before`**: for 10 queries with several faults (hidden key and bad limit; bad limit then unknown sort; unknown sort then unknown filter; file sort; `fields` unknown with a bad limit ...), `parse(...)` returns the error `reference(...)` returns (status, code, field).
- **T2 `only_text_can_match_a_plain_value`**: `classify_filter` gives Exact for `abc`, `null`, `"x"` (with quotes), `2026-01-01`; Exact-bool for `true`, `false`; Exact-empty for `""`; Rust-only for `5`, `-1.5`, `1e3`, ` 5`, `[1]`, `{}`.
- **T3 `search_patterns_cover_every_match`**: `kit` → `%__t%`; `50%_off` → `%50\%\_off%`; `café`, `a"b`, `a\b`, `tab\t` → no SQL; whitespace-only needle → no needle.
- **T3b `only_two_characters_lowercase_into_ascii`**: for every `char` that is not ASCII, `c.to_lowercase()` contains an ASCII character only for U+212A and U+0130.
- **T4 `the_closure_follows_dependencies`**: on a contract with `a: rollup`, `b: a*2`, `c: b + 1`, `d: customer.name`, `e: 1`: closure({c}) = {a, b, c} and no links; closure({d}) = {d} and reads links; no `fields` → all five.
- **T5 `access_rules_translate_only_known_shapes`**: `read_sql` on each rule of the differential contract plus: `owner != user.name`, `owner == ''`, `amount > 5`, a computed field, a 4-hop path, a rule that does not parse (dropped), no granting rule (`1 = 0`), an actor with an empty name, `today() >= '2026-01-01' && owner == user.name` (folds with the test clock to the own-field predicate) and `today() >= '2099-01-01' || owner == user.name`: expected `All` / `Pred` / `Untranslatable` per case, and for `Pred` the exact SQL text on both dialects.
- **T6 `long_index_names_fit_postgres`**: for an entity of 40 characters and a field of 40, the `~a`, `~d`, `~k` names are distinct and at most 63 bytes; short names are `kx_E_f~a` etc.

End-to-end tests in a new `crates/keelson/src/list_tests.rs` (SQLite, `test_support::open`):

- **T7 `fields_returns_named_fields_and_meta_only`**: `fields=title,stage` → every item's keys are a subset of {id, version, created_at, updated_at, title, stage}; `total` and `next_offset` equal those without `fields`; `fields=id` works.
- **T8 `fields_hidden_or_unknown_is_the_same_400`**: as a `own` actor, `fields=secret` (hidden), `fields=weighted_secret` (computed from `secret`) and `fields=nope` → 400 `unknown_field`, field `fields`, messages differing only in the name; as `boss`, `fields=secret` → 200.
- **T9 `fields_with_no_names_is_400`**: `fields=` and `fields=,` → 400 `bad_request`.
- **T10 `one_record_with_fields`**: `GET /records/Deal/<id>?fields=title,weighted&labels=1` → those plus meta, `weighted` correct, `_labels` names the deal.
- **T11 `fields_works_out_only_what_is_asked`**: with 10 deals of 3 lines each, `fields=title` reads no `Line` rows (`db.reads()` difference equals the list query only); `fields=lines` reads the lines in one query.
- **T12 `labels_use_the_full_record`**: entity labelled by a field not in `fields` → `_labels` still names each item.
- **T13 `labels_follow_only_requested_refs`**: `fields=title` → `_labels` has no `Account` entry; `fields=title,account` → it does, and only for accounts the caller may read.
- **T14 `a_page_of_rollups_reads_children_in_one_query`**: 20 parents with 3 children and 2 rollups over the same child: the queries for a 5-row page equal those for a 20-row page; at most 1 child query per (child entity, via).
- **T15 `each_child_is_worked_out_once`**: an entity with 6 rollups over the same child, whose computed value looks up its parent: list of 20 → query count no more than with 1 rollup + 1; values equal `GET` of each record.
- **T16 `batched_totals_equal_one_by_one`**: for 50 random parents, list items' rollups and computed values equal `GET /records/E/<id>` of each, bit for bit (`Value` equality).
- **T47 `children_read_their_parent_as_stored_not_as_the_caller_sees_it`**: a child computed value reads a parent value hidden from the caller (`Line.net` reading `deal.rate`, which is worked out from `secret`, `read: [boss]`); listed by the `own` actor with and without `fields`, the parents' rollups over that child equal what `root` gets for the same records (the value is not computed from a stripped parent).
- **T17 `sort_indexes_follow_the_contract`**: after `ensure_tables`, `sqlite_master` has `kx_Deal_~base`, `kx_Deal_amount~a`, `~d`, `~k` (and for `title`, `stage`, `due`, `at`), none for `account`, `flag`, `file`; after a contract without `index: true` on `amount`, its three are dropped and `kx_Deal_~base` stays.
- **T18 `sqlite_plans_use_the_sort_indexes`**: with 2,000 deals, `EXPLAIN QUERY PLAN` of the Mode E page query for `sort=amount`, `sort=-amount`, `sort=-title`, no sort, the count, and the guard each mention the expected index and none says `USE TEMP B-TREE FOR ORDER BY`.
- **T19 `a_default_page_reads_only_the_page`**: 1,000 deals, `limit=20`: rows read by the list ≤ 20 + 2 (count and guard) and queries ≤ 6 (with no computed fields asked).
- **T20 `a_sorted_page_reads_only_the_page`**: same for `sort=-at&offset=500`.
- **T21 `missing_values_sort_last_across_the_page_edge`**: 12 deals, 5 without `amount`; for every `offset` 0..12 and `limit` 1..4, both directions: equal to `reference`.
- **T22 `ties_keep_creation_order_both_ways`**: raw rows with equal `amount`, equal `created_at`, and `created_at` out of `rowid` order: all pages equal `reference` for `sort=amount` and `sort=-amount`.
- **T23 `mixed_kinds_fall_back_to_the_old_order`**: raw rows with a number in `title`, `""` and `true` in `amount`, a list in `stage`: sorts on those fields equal `reference` and read every row (Mode N); a sort on a clean field still reads only the page.
- **T24 `a_text_filter_finds_a_number_stored_in_it`**: raw row with `title: 5` → `?title=5` returns it (D3).
- **T25 `boolean_and_empty_filters_are_exact`**: `flag=true` (boolean and the string `"true"` stored raw), `flag=false`, `notes=` (missing, null, `""`) equal `reference` and run in Mode E.
- **T26 `meta_filters_and_sorts`**: `id=`, `created_at=`, `updated_at=`, `version=2`, `sort=id`, `sort=-updated_at`, `sort=version` equal `reference` and run in Mode E.
- **T27 `a_datetime_filter_written_with_an_offset_matches`**: `at=2026-11-29T09:30:00+08:00` finds the record stored as `2026-11-29T01:30:00Z` in Mode E.
- **T28 `a_rep_sees_and_counts_only_their_records`**: `linked` actor over 300 deals in 30 accounts (10 theirs): `total` 100, every item readable by `access::can`; the reference count reads all rows to verify SQL visibility (S6).
- **T29 `an_untranslatable_rule_falls_back_and_matches`**: `wide` actor: every random query equals `reference`.
- **T30 `a_wrong_translation_never_shows_a_record`**: `set_strategy(CorruptAccess)`; `own` actor: result equals `reference` (the page re-check fell back); the warning was printed (capture not required).
- **T31 `search_matches_as_before_for_awkward_text`**: needles `k`, `i`, `K`, `İ`, `é`, `É`, `ss`, `ß`, `σ`, `50%`, `_`, `"`, `\`, a digit run, part of an `id`, part of a `created_at`, the `version` number (must not match on version alone): equal `reference`.
- **T32 `search_does_not_reveal_hidden_values`**: `own` actor, `q=<unique secret value>` → `items` empty and `total` 0; as `boss` → 1.
- **T33 `sort_on_a_hidden_field_is_the_plain_order`**: `own` actor, `sort=secret` and `sort=-secret` equal no sort.
- **T34 `a_filter_on_a_hidden_field_is_400_in_both_modes`**: `secret=1` (would be Mode N) and `secret=abc` (would be Mode E) → 400 `unknown_filter`.
- **T35 `rows_without_timestamps_stay_skipped`**: raw rows with NULL `created_at` or `updated_at` are absent and not counted, as before.
- **T36 `values_are_bound_not_spliced`**: filters and `q` of `' OR 1=1 --`, `%`, `_`, `\`, `"` equal `reference`.

Differential tests in a new `crates/keelson/src/list_diff_tests.rs`:

- **T37 `lists_equal_the_reference_on_sqlite`**: seeds 1, 2, 3; 300 random queries × 8 actors (root, boss, own, linked, either, wide, folded, dated) each: `list` equals `reference`.
- **T38 `lists_equal_the_reference_on_postgres`**: same with `test_support::pg`; skipped without the variable.
- **T39 `one_record_with_fields_equals_the_full_record_projected`**: 200 random `(record, fields, labels)`: `get_one_shown` with `fields` equals the full `GET` projected by A.2 (and `_labels` restricted by A.5).
- **T46 `postgres_plans_use_the_sort_indexes`**: as T18 with `EXPLAIN` on PostgreSQL (after `ANALYZE`); skipped without the variable.

MCP tests (in `list_tests.rs`, through `keelson_core::mcp::handle`):

- **T40 `mcp_list_records_pages_in_the_server`**: 500 deals, `list_records {entity, limit: 10}` reads ≤ 10 + constant rows; output keys and values equal the old implementation (kept as a test-local function reproducing today's `list_records` over `reference`).
- **T41 `mcp_typed_filters_keep_their_meaning`**: filters `{"amount": 5000}`, `{"title": "5"}` with a raw number stored, `{"at": "2026-11-29T09:30:00+08:00"}`, `{"secret": "x"}` as `own`, `{"nope": "x"}`, `{"title": ""}` → equal to the old implementation; `{"stage": "Won"}` is pushed (rows read ≤ page + constant).
- **T42 `mcp_fields_projects_and_refuses_hidden`**: `fields: ["title"]` on `list_records` (pushed and not pushed) and `get_record` → projected; `fields: ["secret"]` as `own` → tool error with code `unknown_field`.

UI (static checks on `ui/index.html`, in `list_tests.rs`; the UI has no browser test harness):

- **T43 `the_form_loads_no_pickers_up_front`**: the source of `async function form(` up to the next top-level `function` contains neither `refList(` nor `'/people'`; `function refInput(` contains `focus`.
- **T44 `lists_ask_for_their_columns`**: `async function load(` contains `fields`; `function refList(` contains `fields=id`.
- **T45 `a_line_opens_its_full_record`**: the `open1` definition in `linesBox` calls `api('GET','/records/'`.

Manual checks for commit 10 (Chrome DevTools or Playwright against `keelson serve` with the CRM template plus 300 records; list the network requests):

- **U1** Open `#/Deal`: requests are `/auth/state`, `/whoami`, `/meta`, the notification and inbox polls, and one `/records/Deal?...&fields=...`; no other `/records/*` and no `/people`.
- **U2** Open a deal (read view): its `GET`, its lines list with `fields`, documents; no picker reads.
- **U3** Click Edit, focus the company picker: one `/records/Company?labels=1&limit=200&fields=id`; focus it again: none. Change one field and save: afterwards `GET` the record and compare with the `GET` taken before the edit: only the changed field (and `version`, `updated_at`) differ.
- **U4** At 390 px width: the list request's `fields` includes the card fields; opening a line opens the full record (one `GET`) before its form.

## Docs to update (with the commit that changes the behaviour)

`docs/architecture.md` (Known limits: list, rollup and lookup lines), `docs/performance.md` (new section, commit 11), `docs/ui.md` (lazy pickers, `fields`), `crates/keelson-core/src/openapi.rs` (`fields`), MCP tool descriptions in `mcp.rs`, `skills/keelson/SKILL.md` (`fields=`, `index: true` for sortable columns), `release-notes.json` (via the release-notes skill).

## Accepted limits after this work (written into `architecture.md`)

- Lists that search (`q`), sort or filter on a computed value, filter with a number-, list- or object-like value, sort on a field without `index: true`, or are read by someone whose rule is outside B.6's grammar still read every matching row (narrowed by SQL where exact).
- `q` on PostgreSQL is a sequential `ILIKE` over `data` (about 0.9 s per 100,000 rows of 3 KB measured); a trigram index is a possible follow-up.
- Deep offsets cost what the database needs to skip rows (PostgreSQL about 76 ms at 50,000).


## Review corrections (December 2026)

- S6 overrides the earlier T28 row-read budget: translated access counts are
  verified with the Rust reference count in the same read snapshot. A mismatch,
  including an empty page or an unreadable off-page row, returns the reference
  result. This intentionally pays a full scan for restricted actors until a
  minimal-field streaming verifier is implemented.
- Exact SQL errors roll back the snapshot before using the reference; narrowed
  SQL errors also fall back. Warnings contain no database error or row data.
- The in-memory renderer retains raw parents only for the page. Computed search
  and sorting use bounded temporary batch loaders; other queries re-read raw page
  inputs after paging. Tests inspect the loader's retained stored-row count.
- The clean randomized fixture varies date/datetime values and exercises five
  indexed sorts, search without visible computed fields, multiple identities,
  and a three-link access rule. Test-only counters distinguish exact SQL,
  narrowed Rust, and reference fallback, with at least 50% exact SQL required.
- Projection and batching expectations use the original `fresh()` full-record
  computation before visibility stripping and projection.
- Regression coverage includes boss projection, all metadata filters, version-only
  search, injection inputs, MCP typed equality/offset datetime/hidden-filter
  refusal/page reads, hidden-rate rollups, and offsets spanning the list.
- Both PostgreSQL helpers accept server and full database URLs (and either test
  environment variable), preserve URL options, create isolated databases, and
  drop them on test-worker teardown. `postgres_base_and_full_urls_preserve_options`
  checks URL construction without requiring a server.
- Stored user values literally equal to `current_user` survive editing with loaded
  or unloaded people options (`node --test ui/user-field.test.cjs`); only
  new-record defaults interpret that sentinel. Transaction docs stay on `begin`.
