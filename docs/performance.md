# Performance

How fast the API is, measured the same way each time with
[`scripts/perf.py`](../scripts/perf.py), so a change can be compared with the
numbers before it. Add a new section for each new measurement, newest first;
keep the old ones.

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

One search request at 10 clients took 12 s in this run (p99). Repeating
search and list at 10 clients three times (1,800 requests) did not reproduce
it: the slowest was 0.69 s. It is recorded here as a one-off, most likely a
dropped connection the script retried.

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
access rules (each rule adds a check per record).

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
