# Performance

How fast the API is, measured the same way each time with
[`scripts/perf.py`](../scripts/perf.py), so a change can be compared with the
numbers before it. Add a new section for each new measurement, newest first;
keep the old ones.

## 2026-12-02: lists page in SQL, project fields and batch totals

Measured on Apple M4 Pro (12 cores, 64 GB), macOS 26.5.1 arm64, release
builds, SQLite, with `scripts/list-bench.py`. The deterministic seed-42
fixture contains 50 people, 2,000 accounts, 100,000 orders (about 3 KB of
stored text each) and 300,000 lines. JSONL was loaded with `keelson import`;
both versions received copies of that same database. The baseline is
`b9e73eeb94632c302b7a0c0590153f69aef114e2`.

**These are authenticated HTTP-handler timings, not socket latency.** The
sandbox forbids even loopback sockets, so the ignored test bridge calls the
real HTTP handler, including authentication and response serialization,
inside each release executable. It excludes the listener/thread pool and
network. Other correctness tests ran during parts of the measurement; the
host was not isolated. PostgreSQL was not available and was not measured.

Each scenario has 20 warm-up requests followed by 200 measured requests
(5 for S7, S8 and S11), capped at 120 seconds including warm-up. The
10-client runs distribute those requests among clients. The baseline
omits `fields`, which its API did not support. S13 measures an order plus
three line POSTs together. S12-fields includes labels in both versions.
The scenario definitions are in [the implementation plan](plans/list-performance.md#e-benchmark).

All times below are milliseconds; bytes are mean response bytes. The sample
column is before / after. A dash means the scenario reached its deadline
during warm-up and produced no measured sample, **not** a zero latency.
Partial baseline sample counts also indicate a scenario deadline.

| Scenario | Before p50 / p95 | After p50 / p95 | Bytes before / after | Samples before / after |
|---|---:|---:|---:|---:|
| S1 | 840.82 / 880.12 | 8.30 / 8.63 | 86566 / 6888 | 117 / 200 |
| S2 | 843.48 / 881.35 | 8.97 / 9.69 | 86566 / 86566 | 119 / 200 |
| S3 | 1093.78 / 1139.76 | 8.28 / 8.79 | 86522 / 6911 | 87 / 200 |
| S4 | 1036.65 / 1064.83 | 65.18 / 70.70 | 86504 / 6777 | 95 / 200 |
| S5 | 270.24 / 319.15 | 80.36 / 82.45 | 86527 / 6915 | 200 / 200 |
| S6 | 0.29 / 0.69 | 0.29 / 0.29 | 744 / 744 | 200 / 200 |
| S7 | — / — | — / — | — / — | 0 / 0 |
| S8 | — / — | — / — | — / — | 0 / 0 |
| S9 | 1212.99 / 1227.83 | 194.55 / 200.54 | 86361 / 6725 | 78 / 200 |
| S10 | 1217.07 / 1233.39 | 198.08 / 203.89 | 86304 / 6800 | 78 / 200 |
| S11 | 1226.30 / 1254.46 | 1079.46 / 1081.95 | 84349 / 6364 | 5 / 5 |
| S12 | 0.32 / 0.33 | 0.31 / 0.35 | 3436 / 3436 | 200 / 200 |
| S12-fields | 0.33 / 0.34 | 0.29 / 0.32 | 3514 / 310 | 200 / 200 |
| S13 | 1.43 / 1.54 | 1.60 / 2.62 | 1006 / 1006 | 200 / 200 |
| S14 | 0.68 / 0.71 | 0.73 / 0.77 | 2448 / 2448 | 200 / 200 |
| S1-c10 | 3810.77 / 4225.65 | 15.83 / 21.78 | 85579 / 6890 | 200 / 200 |
| S9-c10 | 4271.92 / 4853.42 | 1169.88 / 1208.03 | 86361 / 6725 | 200 / 200 |

There were no HTTP error responses. S7 and S8 reached the 120-second cap
before completing warm-up in both versions. Baseline S1, S2, S3, S4, S9 and
S10 also reached the cap, retaining the measured samples shown above.
[Raw results](list-performance-sqlite.json) include p99, bytes, returned-row
counts, completed samples and timeouts for every scenario.

**Targets and limits.** S1 and S3 meet the 10 / 25 ms target; S6 and both
single-record variants meet their targets. S1 is about 8% of S2's response
size, below the 30% target. S4 (deep offset), S5 (filter plus sort), S9 and
S10 (linked access) miss their latency targets. Deep paging still visits
skipped index entries and checks timestamp metadata; there is no compound
status-plus-sort index, and linked-rule counts remain expensive on this
dataset. This implementation adds neither optimizer hints nor extra
compound-filter indexes beyond the plan's sort family. Query planning and
count optimization remain follow-up work.

S13's median is about 12% slower, but its p95 is about 71% slower, missing
the 25% write-regression target at the tail. Additional expression indexes
and host variability are plausible contributors; this run does not isolate
their individual effects. S14's median and p95 regress by about 8%, within
the target. S7, S8 and S11 remain deliberately on the in-memory path and
have no latency target.

SQLite additionally uses a separate `(created_at)` index for default
ordering: the specified `(created_at, updated_at)` covering count index
requires a temporary sort for rowid ties. See the [implementation record](plans/list-performance-results.md)
for the file-by-commit allocation, verification and deviations, including
how to run the benchmark over normal HTTP or PostgreSQL outside this sandbox.

## 2026-11-30: requests answered by several threads

**Change.** The program answers requests on several threads
(`KEELSON_WORKERS`, default one per processor up to 8; 6 here), each with
its own database connection, all following the live contract version in the
database. Requests that may write (anything but GET and HEAD) queue for one
lock; reads run in parallel. SQLite takes one writer at a time, and on
PostgreSQL the queue keeps a write's checks (such as `unique`) from being
overtaken by another thread. Dev mode and the Cloudflare Worker still answer one at a time.
Measured on top of the stall fix.

| 10 clients at once | One thread (stall fix) | 6 threads |
|---|---|---|
| Lists per second, 10,000 deals | 17 to 19 | 51 (2.8 times) |
| List 50, median wait, 10,000 deals | 534 to 561 ms | 192 ms |
| Sorted / search, median, 10,000 deals | 633 / 763 ms | 241 / 261 ms |
| Lists per second, 1,000 deals | 263 to 273 | 790 |
| Create / update, median | 20 to 24 ms | 20 to 21 ms |
| Requests over 2 s, or errors | none | none |

Single-client times are unchanged. One 10,000-deal create phase ran at
90 ms median (108 per second); the same slow-write pattern appeared in
earlier single-threaded runs and is put down to disk syncs in Docker's
virtual machine.

**Without the write lock** (first attempt), concurrent writes on SQLite
fought over the file lock: requests waited up to 5 s, the busy timeout, and
6 of 4,000 writes failed. Queuing writes in the program removed both.

## 2026-11-30: stalls fixed (patched `tiny_http` thread pool)

**Change.** The program now uses a copy of `tiny_http` 0.12.0 in
`vendor/tiny_http` with one fix, in `spawn` in `src/util/task_pool.rs`: a new
connection is queued only if an idle thread is left for it after the
connections already queued; otherwise it gets a new thread. `tiny_http`
0.12.0 is the latest release (2022) and upstream still has the old check.
Measured on `main` at `67a7b4d` plus this change.

**Cause, now proven.** A test in the vendored crate starts ten long tasks at
once and waits until all ten run. With the upstream check it fails (only
some start; the rest wait for a running one to finish); with the fix it
passes in 0.44 s.

| Slowest request, 10 clients | Before (3 full runs) | After (2 full runs) |
|---|---|---|
| Any request over 2 s | 8.6 to 16.8 s in every run | none |
| List, sort, search, filter at 10,000 deals | up to 16.8 s | 602 to 871 ms |
| Create and update | up to 8.6 s | 31 to 135 ms |

Single-client times and total throughput are unchanged (a 50-record list of
10,000 deals: 54 to 57 ms; 17 to 19 lists per second). With 10 clients the
median list wait is now about 550 ms instead of 375 to 400 ms: every client
now waits its fair turn behind the other nine, where before a stalled client
dropped out and the rest went faster. Requests still run one at a time; that
is the next change.

## 2026-11-30: computed values only for the returned page

**Change.** A list works out computed fields and rollups only for the page it
returns, unless it is searched (`q`) or sorted or filtered on a computed
field. Each computed expression is parsed once per request instead of once
per record, and once per rollup for child records. Same setup as the
baseline.

| Request (median) | Baseline, 1,000 | Now, 1,000 | Baseline, 10,000 | Now, 10,000 | Now, 10,000, 10 clients |
|---|---|---|---|---|---|
| List 50 deals | 6.6 ms | 3.5 ms | 88 ms | 54 ms (-39%) | 375 to 400 ms (was 895) |
| List 50, sorted by amount | 6.6 ms | 4.5 ms | 100 ms | 65 ms (-35%) | 581 ms (was 1,010) |
| Search (`q=erp`) | 7.0 ms | 5.6 ms | 94 ms | 74 ms (-21%) | 555 to 596 ms (was 828) |
| Filter `stage=Lead` (matches every deal) | 6.4 ms | 3.8 ms | 90 ms | 56 ms (-38%) | 556 ms (was 818) |
| Get one deal | 0.25 ms | 0.25 ms | 0.25 ms | 0.26 ms | 2.0 ms |
| Create a deal | 2.3 to 9.7 ms | 2.6 ms | 2.3 ms | 2.5 ms | 23 ms |

Search gains least because it still needs every record's computed values;
the gain there comes from parsing expressions once. What is left at 10,000
records is mostly reading every stored record (about 25 ms) and dropping the
ones not returned; removing that needs paging in the database.

## Multi-second stalls with several clients (fixed, see above)

Some requests wait 9 to 17 s when several clients connect at once, while the
median stays normal. It is not new and not caused by the change above:

| Run | Slowest request, 10 clients |
|---|---|
| Baseline | search 16.8 s, filter 16.6 s; at 1,000 deals create 8.6 s, update 8.5 s |
| After the change | list 8.9 s, sorted 11.9 s, search 12.3 s |
| After, full suite again | list 9.8 s (client 0, its first request) |
| Targeted repeats (5,800 requests) | 0.69 s; none |

The first versions of this page only showed p99, which hid these, and called
the 12 s request a one-off. That was wrong.

What is known: every stall that was captured in detail was the first request
on a new connection, with no reconnect; stalls last about as long as it takes
other connections to close; and they appear only when several clients
connect at once, in some runs. The likely cause is a race in the thread pool
of `tiny_http` 0.12, the HTTP library the program uses (`spawn` in
`src/util/task_pool.rs`): when several connections arrive while one pool
thread is idle, each can be queued for that one thread, and the rest wait
until another connection closes. A test built to trigger it on purpose did not
(0 of 30), consistent with a narrow timing window, so the cause is not proven.
The Cloudflare Worker does not use this code.

`scripts/perf.py` now prints the slowest request and client reconnects, and
lists every request over 2 s.

## Baseline: 2026-11-29, v0.0.5 (`main` at `9bb3554`)

**Setup.** Native program, optimised build (`cargo build --release`), SQLite,
CRM template, signed in with an owner API key. Server and load generator in
two Docker containers on one Docker network, on a Windows 11 PC (Docker with
6 CPUs and 10 GB). Every request succeeded.

Times are the median (p50) per request; throughput is requests per second.
"10 clients" means 10 clients sending at once.

| Request | 1,000 deals | 10,000 deals | 10,000 deals, 10 clients |
|---|---|---|---|
| Health check | 0.2 ms, 4,600/s | 0.2 ms, 4,500/s | 1.9 ms (p99 7 ms) |
| Get one deal | 0.25 ms, 3,600/s | 0.25 ms, 3,560/s | 2.0 ms, 4,270/s |
| List 50 deals | 6.6 ms, 150/s | 88 ms, 11/s | 895 ms (p99 967 ms) |
| List 50, sorted by amount | 6.6 ms, 145/s | 100 ms, 10/s | 1,010 ms |
| Search (`q=erp`) | 7.0 ms, 138/s | 94 ms, 11/s | 828 ms |
| Filter on a link field (`company=`, indexed; 14,000 deals) | | 53 ms, 19/s | 532 ms |
| Create a deal | 2.3 to 9.7 ms, 100 to 420/s | 2.3 ms, 420/s | 19 ms, 500/s |
| Update a deal | 9.0 ms, 110/s | 8.8 ms, 135/s | 19 ms, 500/s |

**What it shows.**

- Reading one record and writing are fast enough for a team.
- Listing, sorting, searching and filtering cost about 9 ms per 1,000 records
  of the entity, whatever the page size. The server reads every record,
  checks access, and works out computed fields and rollups for all of them
  before it pages (`handle` in `crates/keelson-core/src/lib.rs`).
- The server handles one request at a time, so with 10 clients every list
  waits for the others (about 0.9 s at 10,000 deals), and so does any other
  request that arrives meanwhile.
- Writes ran at about 100 per second during the first phase and about 400
  per second later, with the same code and data shape. The likely cause is
  disk-sync time inside Docker's virtual machine; treat 100 per second as
  the cautious figure.

**Not measured yet:** PostgreSQL, the Cloudflare Worker, and people with
access rules (each rule adds a check per record). A rule that reads through
links adds, per list, one query per link and per 100 distinct linked
records (records read by id), not one per row; pinned by
`access_links_tests::a_list_reads_linked_records_in_batches`.

## How to reproduce

```bash
docker network create keelson-perf
docker run -d --rm --name keelson-perf-srv --network keelson-perf \
  -v "$PWD/target/release:/k:ro" -v "$PWD/templates:/tpl:ro" rust:1-bookworm bash -c \
  'mkdir /w && cd /w && cp /tpl/crm/contract.yaml . && /k/keelson key create --name perf --scope owner > key.txt && /k/keelson serve --host 0.0.0.0 --port 8080'
KEY=$(docker exec keelson-perf-srv grep -o 'kl_[A-Za-z0-9_-]*' /w/key.txt)
docker run --rm --network keelson-perf -v "$PWD/scripts:/s:ro" python:3.12-slim \
  python3 /s/perf.py http://keelson-perf-srv:8080 "$KEY"
docker rm -f keelson-perf-srv && docker network rm keelson-perf
```

Build the program for Linux first (the container runs Linux): for example
`docker run --rm -v "$PWD:/src" -w /src rust:1-bookworm cargo build --release -p keelson`.
The script prints one line per scenario and a final `JSON` line with every
result.
