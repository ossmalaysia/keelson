# Learning

What did not work, so it is not repeated. One line each:
`- <area>: <what failed> -> <do this instead> (<why>)`.
Keep it under 60 lines: merge, replace, or delete lines that code, tests or
docs now enforce. Hooks in `.claude/settings.json` prompt for entries.

- git: assumed branch was current -> `git fetch origin main` and compare before claiming a gap (concurrency had already merged)
- agents: parallel subagents hit the 5-hour usage limit -> resume them with SendMessage after reset, never respawn (work is kept)
- git: commits without `Signed-off-by` fail the `dco` check -> ask the owner; with their OK: `git -c user.name=.. -c user.email=.. rebase --signoff origin/main` + force-with-lease
- shell: `rm` in compound commands is blocked by the safety check -> write to a fresh file name instead of deleting
- approvals: `set` fields were editable after the move -> engine refuses changes to them outside their move
- documents: setting entity `access` aside for an outside audience let rollups/lookups/lines the viewer cannot read leak -> hide `outside_hidden` (read lists only) PLUS the viewer's own `access::hidden`, and filter lines by the viewer (documents.rs `hidden_for`)
- worker: re-running a request after fetching R2 bytes repeated committed writes -> core refuses with `fetch_needed` before writing and the worker re-runs only then (`files::take_fetch_refused`)
- documents: a freeze worked values out with a plain `Loader`, so lines read the stored parent, not the write -> render inside a write with `Loader::with_pending` (as parts.rs does); in a batch, render at the end from the final records
- documents: anything shown for a kept version (list: filename, hash, size) leaks like the version itself -> gate it with `may_open`, as serving is
- worker: a refusal after `numbering::assign` skips a number (no rollback) -> check, prefetch and dry-render before assigning (`documents::prepare`)
- pdf tests: lopdf `extract_text` returns nothing for CID (Identity-H) fonts -> read text back through each font's ToUnicode map (layout_tests `page_text`); `pdftotext` is the second opinion
- pdf viewer: a PDF in a `sandbox` iframe, or served with CSP `sandbox`/`object-src 'none'`, is blocked by browsers' viewers -> PDFs get `frame-ancestors 'self'` only and an unsandboxed frame (documents.rs `pdf_headers`, ui `viewDoc`)
- pdf: a row/box taller than a page emitted all its ops on every page it spans (quadratic: 40k lines = 66 s, 3 GB) -> each page takes only the ops whose extent meets it (`Pager::place_tall`), and chars/ops/pages are capped before the work
- pdf images: decoding a whole PNG into memory let a 280 KB file take ~714 MB -> refuse by header size first, inflate/convert/re-deflate a row at a time (Predictor 15), never hold samples uncompressed
- lookups: a linked record was loaded with all its rollups, so a line reading `quotation.tax_rate` re-summed every line on each write (quadratic: 199-line batch 7.4 s) -> work out its computed values only when a path reads one (`lookups::prefixes`), a `Loader` reads each record/children list once; pin it by rows read (`Db::reads`), not time
- postgres: a NULL parameter was sent as a text null, refused for a BIGINT column (`pdf_size` of a document kept without a PDF) -> `backends::AnyNull` accepts every type; test kept documents on PostgreSQL too (kept_import_tests)
- automations: a `move:` action sent as PATCH {state: to} let `find_move` make another transition to that state -> check the named move is in its `from` states and is the one `find_move` picks (`run::named_move`)
- access: a `where` on the linked entity made every lookup, total, `{link.code}` number and document across the link hidden or refused for scoped roles -> accept the link when the linked rule is the same condition seen through it (`access::reaches`/`implied`, compared by structure, whole conditions only); a `can` without the database would silently deny link rules, so `can` takes it and lists prefetch (`Links`)
