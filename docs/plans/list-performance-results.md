# List performance implementation record

Changes are intentionally uncommitted. The baseline is `b9e73eeb94632c302b7a0c0590153f69aef114e2`.
All paths below are relative to `engine/`; files appearing more than once contain hunks for multiple planned commits.

## Planned commit ownership

| Commit | Files / hunks |
|---|---|
| 1 — reference extraction | `crates/keelson-core/src/{listing,lib}.rs`; `crates/keelson/src/{main,list_tests}.rs`; `docs/architecture.md` |
| 2 — differential oracle | `crates/keelson/src/{test_support,list_diff_tests,main}.rs`, `list_diff_contract.yaml` |
| 3 — projection | `crates/keelson-core/src/{listing,lib,labels,inbox,openapi}.rs`; `crates/keelson-engine/src/lib.rs`; `crates/keelson/src/list_tests.rs`; `docs/architecture.md`; `skills/keelson/SKILL.md`; `scripts/smoke.py` |
| 4 — batches | `crates/keelson-core/src/{lookups,lib,listing}.rs`; `crates/keelson/src/list_tests.rs`; `docs/architecture.md` |
| 5 — indexes | `crates/keelson-core/src/{db,lib}.rs`; `crates/keelson/src/{backends,unique_tests,list_tests}.rs`; `docs/{architecture,spec}.md`; `skills/keelson/SKILL.md` |
| 6 — exact pages | `crates/keelson-core/src/{db,listing}.rs`; `crates/keelson/src/{backends,list_tests}.rs` |
| 7 — SQL access | `crates/keelson-core/src/{access,listing}.rs`; both `keelson-core/Cargo.toml` and `keelson/Cargo.toml`; `crates/keelson/src/list_tests.rs` |
| 8 — search narrowing | `crates/keelson-core/src/listing.rs`; `crates/keelson/src/list_tests.rs`; `docs/architecture.md` |
| 9 — MCP | `crates/keelson-core/src/mcp.rs`; `crates/keelson/src/list_tests.rs`; `scripts/smoke.py` |
| 10 — UI | `ui/index.html`; `docs/ui.md`; `crates/keelson/src/list_tests.rs` |
| 11 — benchmark and notes | `scripts/list-bench.py`, `scripts/list-bench/{contract.yaml,bridge.rs}`; bridge registration in `crates/keelson/src/main.rs`; `docs/performance.md`, `docs/list-performance-sqlite.json`, this report; `release-notes.json`, generated `site/public/releases.html` |

## Test organization

Numbered cases are marked in `list_tests.rs`; related cases share tests and fixtures instead of duplicating database setup. T6 also has an offline PostgreSQL-dialect unit test in `db.rs`. T37/T38 use seeds 1, 2, 3, 400 API-created deals plus 40 anomalous raw rows, 300 generated queries and eight actors. T39 compares 200 projected single-record reads to full reads. The fixture includes linked access, user/clock folding, nested rollups and a child expression reading its parent's computed rate.

The permanent `reference()` does no SQL narrowing; the automatic strategy and the test-only corrupt-access strategy are compared against it. Existing access, lookup, rollup, caching and remote-access tests remain in the workspace suite. Test hooks are enabled only by the native crate's development dependency.

PostgreSQL cases accept `KEELSON_TEST_POSTGRES`, with `KEELSON_TEST_PG_URL` as an alias, and create an isolated schema on the supplied connection. Without either variable they print a skip message. PostgreSQL was not run in this sandbox.

## Validation results

- Targeted numbered-case tests passed throughout implementation, including access, batching, projection, paging, SQL plans and large-version ties.
- Final `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 cargo test --workspace -- --test-threads=4` passed: 349 native, 86 core, 13 engine and 26 expression tests (474 total), zero failures, one intentionally ignored benchmark bridge. Native tests finished in 713.45 seconds. PostgreSQL-dependent cases skip without a connection variable; they are not evidence of PostgreSQL execution.
- The final differential run includes every stored/computed/meta sort field in both directions, arbitrary projection subsets and broader filter/search values. It compares the automatic strategy to the permanent in-memory oracle.
- Final `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 cargo build -p keelson-worker --target wasm32-unknown-unknown --release` passed. The existing unused workspace `serde` dependency warning remains.
- JavaScript parsing, Python syntax checks, release-note generation checks and `git diff --check` passed. HTTP smoke was attempted but blocked by the sandbox's loopback restriction, as described below.
- SQLite benchmark completed for both versions; full measurements and timeout/sample information are in `docs/list-performance-sqlite.json`, with the comparison and target assessment in `docs/performance.md`.

## Deviations and constraints

- SQLite adds `kx_<Entity>_~order` on `(created_at)` in addition to the specified covering `~base` index. EXPLAIN confirmed that `(created_at, updated_at)` requires a temporary sort for rowid ties. The separate index satisfies T18 without giving up covering counts.
- Meta `version` sorting explicitly converts to floating point, matching the reference's `f64` comparator. Ordering integers directly, as the plan proposed, would reorder ties above 2^53; a regression test pins this case.
- MCP filters whose names are REST control words stay on the typed fallback. Even if declared, pushing `q`, `sort`, `limit`, `offset`, `labels` or `fields` would change their meaning.
- Tests are grouped in the native crate so the requested `cargo test -p keelson <filter>` commands exercise the cases. Existing index tests now distinguish old equality indexes from the new `~` index family.
- The random fixture uses deterministic raw lines/parts and API-created deals. Smaller dedicated fixtures isolate query counts, null-page boundaries, typed MCP comparisons and mixed kinds. T47 checks the raw loader's child result and compares only readable parent totals; a total hidden by the existing transitive field rules must remain absent.
- The sandbox rejects even loopback `bind`/`connect` with `Operation not permitted`. `scripts/smoke.py` therefore cannot start its server. Wrangler is installed, but its local server and Worker smoke test have the same restriction. U1–U4 live-browser checks could not run; static UI checks and JavaScript parsing run locally.
- Benchmark measurements use the actual authenticated HTTP handler in-process, including response serialization, but exclude sockets and the native listener/thread pool. The same bridge is compiled into the baseline and current release test executables. These are handler timings, not end-to-end HTTP latency. The Python script also supports normal HTTP outside the sandbox.
- The benchmark runs on Apple M4 Pro (12 cores, 64 GB), macOS 26.5.1, arm64. Other correctness tests ran during parts of the measurements; the host was not isolated. Scenario timeouts and completed sample counts are retained. Performance target misses are documented in `docs/performance.md` rather than treated as correctness failures.

## Reproducing the benchmark

```sh
cd engine
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 cargo build -p keelson --release
python3 scripts/list-bench.py --seed --cli target/release/keelson \
  --database /tmp/listbench.db --keys /tmp/listbench-keys.json
```

The seed command validates the contract, generates deterministic JSONL and imports it using the CLI, then creates the three API keys. Use a fresh copy of the imported database for each version. For PostgreSQL, supply a disposable database URL with `--database` or `KEELSON_TEST_POSTGRES`; no Docker is required by the script.

For normal HTTP, start that version of `keelson serve` against the database copy and run:

```sh
python3 scripts/list-bench.py --base http://127.0.0.1:8932 \
  --keys /tmp/listbench-keys.json --output results.json
```

For a socket-free run, build `cargo test -p keelson --release --no-run --message-format=json`, take the test executable from the compiler artifact, and pass it with `--bridge <executable> --database <copy>`. For the baseline, copy `scripts/list-bench/bridge.rs` into its native test modules and register it; use `--baseline` to omit unsupported `fields` parameters. The script reads each actor's `/meta` before deriving projected columns, stops on unexpected HTTP responses, and caps each scenario at 120 seconds.
