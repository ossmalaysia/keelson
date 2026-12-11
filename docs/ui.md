# The admin screen

The admin screen is the web page you get at `/` when you open a Keelson server: sign in, browse and edit records, review changes, read the contract, connect an AI client, manage people and keys.

It is one file, `ui/index.html`, with its styles and script inline. The server embeds it in the program (`include_str!`) and serves it as is, so the same file runs in the binary, the container and the Cloudflare Worker. There is no framework, no build step and nothing fetched from the internet (no CDN, no web fonts), so it works offline and inside a Worker. Keep it that way: Keelson is a backend, and this screen is the built-in way to look after it, not a product front-end.

## Design tokens

Every colour, size and gap comes from a CSS custom property declared at the top of the `<style>`. There are two colour sets: light in `:root`, dark in `:root[data-theme=dark]` and, repeated, inside `@media (prefers-color-scheme:dark){:root:not([data-theme=light])...}` so that with no stored choice the page follows the operating system.

| Token family | Used for |
|---|---|
| `--color-bg`, `--color-surface`, `--color-surface-sunken`, `--color-surface-raised` | Page, controls, quiet fills and overlays |
| `--color-text`, `--color-text-muted`, `--color-text-disabled`, `--color-text-inverse` | Text roles |
| `--color-border`, `--color-border-input`, `--color-border-strong`, `--color-focus` | Dividers, control edges and focus rings |
| `--color-accent`, `--color-accent-hover`, `--color-on-accent`, `--color-accent-subtle`, `--color-accent-subtle-text` | Primary actions and accent chips |
| `--color-danger*`, `--color-on-danger`, `--color-success*`, `--color-warning*`, `--color-info-*`, `--color-neutral-*` | Semantic solid, text and subtle-fill tones |
| `--color-hover`, `--color-selected`, `--color-link`, `--color-overlay`, `--color-paper` | Interaction, links, scrims and preview backgrounds |
| `--color-toast-bg`, `--color-toast-text` | Inverse notifications |
| `--space-0` through `--space-8` | Spacing: 0, 4, 8, 12, 16, 20, 24, 32, 48 px |
| `--font`, `--mono`, `--text-xs` through `--text-2xl`, `--leading-*`, `--weight-*` | Typography |
| `--radius-sm`, `--radius-md`, `--radius-lg`, `--radius-full`, `--shadow-1` through `--shadow-3` | Corners and elevation |
| `--control-h-sm`, `--control-h-md`, `--control-pad-x`, `--control-pad-x-sm`, `--tap` | Control sizes; 28/36 px desktop and 44 px phone targets |
| `--border-w`, `--focus-w`, `--focus-offset`, `--icon-*` | Borders, outlines and icons |
| `--dur-fast`, `--dur-base`, `--ease-out`, `--dur-debounce`, `--dur-toast` | Motion, picker debounce and toast lifetime |
| `--z-*` | Sticky, popover, drawer, dialog, palette, sign-in, banner and toast layers |
| `--side-w`, `--rail-w`, `--topbar-h`, `--drawer-w`, `--measure-*` | Shell dimensions and content widths |
| `--size-*`, `--bar-w`, `--bar-w-lg` | Component dimensions, including table limits and the retained 84 px card image height (`--size-card-image`) |

Raw palette tokens stay inside the single `tokens:start` / `tokens:end` block.
Components use semantic tokens. The old compatibility aliases have been removed.
`--banner-stack-h` is published by the banner stack's resize observer;
`--share` is the Table bar's runtime percentage (default 0%) and
`--email-height` is the Email card's measured frame height. Breakpoint conditions remain literal 768/769 px values.

## Components

Screen renderers compose the shared `ui.*` helpers:

- Actions: `ui.button`, `ui.iconButton`, `ui.icon`, `ui.link`; button kinds are primary, secondary, ghost, danger and danger-secondary, with md/sm sizes.
- Values: `ui.chip` with `ui.toneFor` lifecycle tones, and `ui.counter`. Enum values retain `humanEnum` formatting.
- Forms: `ui.input`, `ui.textarea`, `ui.select`, `ui.checkbox`, `ui.toggle`, `ui.fileInput`, `ui.refPicker`, `ui.field` and `ui.formError`. `.field-grid` lays out fields; `.form-row` wraps fields and their action. `.field-label.is-sr` preserves accessible labels when the visible control is self-describing.
- Read view: `dl.read-list` contains `.read-item` with `dt.read-label` above `dd.read-value`; `.read-item-full` spans long text/files. `details.read-section` retains folded contract sections and `.read-heading` introduces Worked out. Read-only dialogs widen past six values.
- Markdown fields span the full width in forms and record pages. `markdownView` opens on Preview with a Preview / Source control above the text. `markdownInput` uses the same control and opens on Edit with a Preview option. The `.md` content uses the current theme and keeps wide tables in keyboard-focusable scroll regions.
- Code view: `pre.code-view` holds `.code-line` rows, each with a `.tok-ln` line number and `.tok-key`, `.tok-str`, `.tok-num`, `.tok-com` spans coloured from the semantic text tokens; a search match is a `mark`. The Contract page uses it for reading (parts fold as `details.read-section`), beside the plain editor.
- Content and feedback: `ui.card`, `ui.banner`, `ui.appBanner`, `ui.toast`, `ui.empty`, `ui.skeleton`. Card/File subparts include `.card-image` and `.file-preview`; inbox summaries use `.meta-list` and notifications use `.notice-item`.
- Email: a sending record starts with a `ui.card` that shows addresses, subject,
  attachment names and sizes, preview problems, and the latest send status. The
  `.email-message` contains a white, sandboxed `.email-frame` and a hidden
  `.email-measure` that sizes the frame to the message. Approval items open this
  record page by subject. The Connectors email log uses `ui.table` with phone
  cards and Load more.
- Overlays: `ui.dialog`, `ui.sheet`, `ui.menu`, and promise-based `ui.confirm`, `ui.prompt`, `ui.notice`, with focus trapping/return and explicit layer tokens.
- Lists: `ui.table`, `ui.listItem`, `ui.pager`, `ui.loadMore`; tables retain numeric alignment, sortable headers, one record-link Tab stop per row, truncation titles, optional phone cards and scrolling inside `.table-wrap`.
- Related records: `relatedSections` draws a record's `related` sections as `ui.card`s (a `ui.table` with phone cards, or a timeline list with Load more). A table row whose entity has its own sections ends with a chevron IconButton ("Show related for …", `aria-expanded`, `aria-controls`) that opens a `tr.related-nested` under the row with that record's cards, one level deep, kept between toggles.
- Layout: `ui.pageHeader`, `ui.toolbar`, `ui.actionBar`. Moves, tools and destructive/dismiss actions remain separate; phones show one action plus More at equal widths.
- Navigation: `ui.navItem`, `ui.navGroup`, `ui.segmented`, `ui.user`, and IconButtons for the top bar and collapse control. The expanded sidebar and phone drawer remain words-only; rail tiles and counters remain available. The top title hides while the page heading is visible.

The lower-priority `base` layer keeps shell layout, native element defaults and
rules that still have JS users: `.p` for offline retry, `.mut`/`.er` for routing
and Explain messages, `.crumbs` for record-error navigation, `.xp`/`.sub` for
Explain details, and the compact `cardEl` renderer's `.rc`, `.rm`, `.rt`, `.rs`,
`.rr`, `.ra` and base `.chip`. `.fbtn` and `.cbtn` remain review-fixture hooks.
Remove a rule only after its last user disappears; the class test checks both
directions. Default component variants and structural subparts have explicit
selectors sharing their existing styles.

## Preferences

Saved in the browser's `localStorage`. Every access is wrapped in `try/catch`, so a browser that blocks storage still works.

| Key | Values | Meaning |
|---|---|---|
| `keelson.theme` | `system`, `light`, `dark` | Theme. `system` (or nothing) follows the operating system |
| `keelson.menu` | `rail`, `full` | Desktop menu collapsed to a narrow rail, or full |
| `keelson.fold` | JSON, for example `{"build":1}` | Which menu groups are folded |

A small script in `<head>` sets `data-theme` and the rail before the page paints, so there is no flash of the wrong theme.

## Phones

At 768 px wide or less the menu leaves the page and becomes a drawer. A top bar shows the app name and a menu button; tapping a menu item, the dimmed backdrop or Escape closes it. Content uses the full width, the search box takes its own row, tables scroll sideways inside their card, the record dialog fills the screen, and controls use 44 px touch targets. The rail and the collapse button are desktop only. Lists turn into a stack of cards (each cell labelled with its column through `data-l`), a record's buttons stay at the bottom of the screen while it scrolls, and tap targets are at least 44 px (`--tap`).

## Addresses, search and records

- Every screen has an address, so a link can be shared and Back works: `#/Customer` (a list; `?q=`, `sort=`, `offset=` and `field=value` filters are kept in it), `#/Customer/<id>` (one record on its own page), `#/Customer/new`, `#/Approvals` (the approval inbox, `GET /api/v1/inbox`), and `#/Notifications`, `#/Settings` and the other pages. `hashchange` is the one way a screen opens (`route()`).
- The menu is `/meta`'s `menu` tree: groups inside groups, each folding (remembered in `keelson.fold`); the order is the engine's, never worked out here.
- Search and go to: `/` or Ctrl/Cmd+K (or the search box at the top of the menu, and the magnifier on phones) opens a box that matches menu entries by name and records anywhere through `GET /api/v1/search`.
- Lists: choices show as chips, numbers line up on the right, dates are written the reader's way (a datetime at midnight as a date; when a record was made or changed as "5 minutes ago"), and a row of filters offers each column that is a choice, yes/no, a person or a link to a short list (the list endpoint's own `?field=value`). An empty list says so and offers New; an empty search offers to clear it.
- A record's page shows its stage and a button for each move the person may make (from `/meta`: `allowed`, and each move's `title`); a move that asks for fields (`inputs`) asks in a dialog, and the server's message (a guard) is shown there. Locked records say why. Leaving a page with changes not saved asks first. Lines open over their header.

## Live updates

The screen takes a live cursor before its first data load. Visible tabs for the same signed-in person share one event stream using a Web Lock and BroadcastChannel when both are available. The screen checks on returning to view and on push. If streaming is unavailable, it checks every three seconds, or every fifteen seconds after five minutes without input, and retries the stream with jitter. After forty seconds of stream silence it checks the cursor, at most once a minute. If the session ends or a sign-in gate answers, a banner offers **Sign in**.

The open list, including an admin's Audit log, checks changed record types from its links, lines, related sections and worked-out fields. It compares the returned rows and labels, keeps the search, filters, sort, focus, scroll and pages loaded with **Load more**, and catches up when an open control or selection is finished. The bell follows the live unread count. Notifications and the current Calendar period refresh quietly. Approvals and its count refresh at most every fifteen seconds and wait for an open decision. Summaries refresh at most every thirty seconds using the selected **From** and **To** dates. Date-based pages check again when the local day changes. Screens such as Settings, Changes, Files and Backups keep their own loading behavior.

An open record shows **This record has new information** when a newer version or changed details are available. An edit or move shows **This record was changed by someone else** when that record's version advances. **Load latest** keeps the page's scroll position and asks before discarding edits. A record that is no longer readable is shown as unavailable.

## Installed app

`/manifest.webmanifest` and `/sw.js` (see `crates/keelson-core/src/pwa.rs` and `ui/sw.js`) make the screen installable. The service worker keeps only the page and its icons; it never answers for `/api/`, `/mcp`, `/oauth/`, documents or files. Without a connection the page says so (`#off`) instead of showing anything kept. Sign-in has its own layer (`#si`), so a session that ends mid-edit asks for the password over the open form instead of replacing it.

## Changing it

Follow [the design-system rules](plans/ui-design-system.md#41-rules-for-every-step):

1. Use tokens only: no literal colours, sizes or durations outside the marked block. The automated check permits breakpoint conditions and 0/1 px; write borders with `--border-w`. Keep the dark blocks identical and preserve the contrast thresholds.
2. No inline styles: no HTML `style=`, JS `style:` props, `.style.` assignments or `cssText`. Only `style.setProperty('--…', …)` for a runtime custom property is allowed.
3. Compose components. A new class must belong to a component in plan section 3, or be documented there and here in the same change.
4. No native `confirm`, `alert` or `prompt`; use the asynchronous `ui` helpers. The install event's `prompt()` is allowed.
5. Preserve URLs, API calls, localStorage keys, permissions and behaviour. List every UI text change in the change report or commit message.
6. Do one migration step at a time. Run the gallery and tests, and record the step's checklist. Review the whole gallery at 390/1440 in light/dark, including keyboard, screen-reader and reduced-motion passes; only tables may scroll sideways. Screenshots are reviewer work when assigned that way.
7. Keep existing tests passing. Start with `grep -n "index.html" crates/*/src/*.rs` from `engine/` to find source assertions. Never remove assertions to make a migration pass.

Keep the one-file/plain-JS/no-build/no-external-resource constraint. From `engine/`, run:

```sh
cargo test -p keelson ui_ -j 4
cargo test -p keelson remote_ -j 4
node --test ui/case-text.test.cjs   # the Tests page's own text reader and writer
node --test ui/live.test.cjs        # live feed and refresh scheduling
node -e "const s=require('fs').readFileSync('ui/index.html','utf8');new Function([...s.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map(x=>x[1]).join('\n'));console.log('ok')"
```

`crates/keelson/src/ui_tests.rs` is registered in `main.rs`. Its checks cover the
single token block, theme parity, defined tokens, contrast, strict colour and
inline-style bans, native dialogs, Unicode icons, component composition and
retained behaviour. `ui_classes_exist` compares class assignments (including
finite helper variants) with CSS selectors in both directions;
`ui_no_literal_sizes` checks sizes, motion durations and layer values globally.
The gallery validation/import test checks all 264 fixture records. No browser,
server or additional dependency is needed for these tests. Screenshot and
interactive verification remain separate from these source checks.

## Build > Changes

`#/Changes` shows 25 changes per page with proposals first and the newest in each group first. Cards show the proposer and status, plus the applied contract version, breaking-change hint and test counts when available. “Show details” loads the report and failed test names and messages on first open. Proposals open automatically, and owners get “Approve and apply” and “Reject” after the report loads. The pager shows the page number and range and returns focus to the list after a page turn.

## Build > Tests

`#/Tests` (build scope and up, beside Changes and Contract) has three cards: the kept test cases (run one or all; results live only while the page is open), a form that writes a new case (owner), and a trial of one rule on one record that can be kept as a case (owner). The form writes the case as YAML text and the text is what Check runs and Save keeps: a hand edit stops the form rewriting it. The page reads and writes that text itself (`caseText`, `caseRead`: the shapes cases use, no library; `node --test ui/case-text.test.cjs`). The kept cases are a compact list (`.test-list`, a `.list` whose menus may overflow it): one `.test-row` per case, a `<details>` whose summary is a `.list-item` (name, what it does in words, a Passed / Failed / Not run chip; one line each, wrapped in full once the row is open) and whose `.test-row-body` holds the notes, the failures as danger banners, the rules that ran, Run and, for an owner, a More menu (Edit, Delete). Above it: the totals line, then `.test-tools` (a toolbar whose search takes a whole line on a phone): a search by name, All / Failed / Passed, and Run all. 25 rows show at a time with Load more. After Run all the filter goes to Failed when any failed (up to 5 failed rows open themselves) and All lists failed first, then not run, then passed. One rule lets text wrap inside a table cell that holds a folding row or a hint. `ui/fixtures/capture-tests.js` answers the page's calls with made-up data for each state (empty, several, after a run, the form filled in, a trace, a draft).

## Build > Automations

`#/Automations` (build scope and up, after Tests in the Build menu; hidden when the contract has no automations, which the screen learns from one `GET /api/v1/automations` at start-up) has two cards built only on the existing automation calls: "Rules" (title, what fires it in words, Done / Skipped / Failed counts with a danger chip for failures, Pause or Resume behind a confirmation) and "Failed runs" (rule, record link, step, error with backticks removed, when, attempts, and per row "Try the rule" and "Run again"). Both tables are `cardsOnPhone`; errors from an action appear inside the card. Pause, Resume, Run again and Try the rule are the owner's. "Try the rule" sets a module variable (`triedPreset`) and opens `#/Tests`; the "Try a rule" card reads it once, chooses that rule and record and runs the trial. No new class. Text: the top hint, "No rule has failed.", "Step n" (the run's step index plus one). `ui/fixtures/capture-automations.js` fakes the API for each state (empty, several, after Run again, paused, an action error).

## Summaries

`#/Summaries` is available to every signed-in person beside Notifications when one
startup `GET /api/v1/views` returns summary views. The cached catalogue supplies
cards in API order. Calendar views are listed separately and are excluded from
the Summaries period controls and cards. Each card runs `GET /api/v1/views/<name>`.
The heading is
“Summaries” and the hint is “Worked out now from the records you can see. Ask your
AI client for charts.” The period bar (`.sum-period`) shows only when some view has
a date: labelled “From” / “To” date inputs side by side (also on a phone), a ghost
“Clear” when a bound is set, and a hint naming the views it bounds (“The period
applies to …. The others cover all time.”). Bounds stay in the hash; cards for
views without a date say “All time”.

On a desktop each card shows the label, muted description, and a `cardsOnPhone`
table of groups and visible measures. Enums, reference labels, calendar buckets,
counts and money are formatted for the reader. Table subpart `.table-bar` uses
`--share` for its width, `--color-accent-subtle`, `--radius-sm`, and
`--size-handle-h`. The bar follows the first money measure whose currency is
grouped (else the first measure) and is scaled separately for each grouped
currency. The default `--share` lives in the token block; only that property is
set by the page.

On a phone (`.sum-list`) the groups are split by every grouped currency. Each part
has a `.sum-head` (the currency, “No currency” last, and the part's totals of
every visible measure, added in cents within that one currency and left out when
groups were truncated), then one `ui.listItem` per group: the other group keys as
the title (“All records” when none), the bar measure as the amount, the other
measures and “N without <measure>” as the subtitle, and the bar under them. A view
without a grouped currency gets a “Total” heading when it has more than one group.
Totals never add different currencies.

Footers say “N records · as of <time>”, “M without <measure name>” when applicable,
and “Showing X of Y groups” when truncated. A null group is named after its field
(“No currency”, “No customer”); a sum whose every record lacks the field (known
when the view also counts) says “No <measure>” instead of 0.00. An empty view says
“Nothing in this period.” (dated) or “Nothing to show yet.”: an empty state on a
desktop, one line on a phone. Skeletons show pending calls; server errors stay
inside their card, including the `too_many_records` message.

A row has one Tab stop. It calls the same view with JSON scalar `group.<entry>`
values and the selected bounds, then opens a record sheet. Labels come from
`GET /api/v1/records/<Entity>?id.in=...&labels=1&limit=50&fields=id` in batches of
50. Links use `#/<Entity>/<id>`; a truncated result says “and more”. If label
loading fails, record IDs remain linked and the sheet shows the server error.
The current list implementation does not accept `id.in`, so the sheet is used
instead of a filtered list. REST cannot represent an empty drill-down group;
that case shows “This server cannot open records for an ungrouped summary.”
No Rust logic is changed here.

`ui/fixtures/capture-summaries.js` fakes the catalogue, view and label calls for
several views, an empty period, truncation, a `too_many_records` error, and a
record sheet at 390/1280 in light/dark. Browser capture and interaction review
are assigned to the reviewer; the script also checks currency bar widths,
request bounds, label chunk sizes and one Tab stop per row.

## Calendar views

A view with `layout: calendar` appears by its label at the start of its entity's
menu group and in the command palette. For an ungrouped entity it appears just
before the entity, and for an entity outside the menu it appears beside Summaries.
Both pages use the startup `GET /api/v1/views` catalogue.

`#/Calendar/<name>?at=YYYY-MM-DD&show=month|week` opens the period containing `at`.
The defaults are today in the workspace time zone and Month. Previous, Today,
Next, the Month/Week switch and the declared enum and reference filters update
the address. Back and Forward restore that selection, and the address can be
shared. Reference filters use the record picker. The selected filters are sent
with the inclusive `from` and `to` dates to `GET /api/v1/views/<name>`.

On desktop, Month shows four to six Monday-first weeks and requests every day it
shows, including the muted days from adjacent months. A day shows up to three
record links and a “more” button opens all its records in a sheet. Week shows
seven days with one row per lane, sorted by label. The lane headings stay in
view when scrolling sideways. Without configured lanes the week has one
unlabelled row. On phones, Month and Week show an agenda of days with records.
Month on a phone covers the named month, and Week covers Monday through Sunday.
Records spanning days appear on each covered day in the displayed range.

Chips link to the records and have accessible labels with the record label, lane
when available, colour value and date. The legend lists the colour values shown
in the result and uses “Other” for records without a colour. An empty desktop
period keeps its grid. A truncated result shows the number of records shown and
the total, with a prompt to filter or shorten the period.

## HTTP caching

The HTML (`/` and `/index.html`) and `/manifest.webmanifest` carry strong
ETags computed from the exact response bytes and `Cache-Control: no-cache`:
browsers may store them but must revalidate before reuse. App icons also carry
ETags and use `public, max-age=86400`. `/sw.js` always uses `no-store`.
Matching `If-None-Match` validators (including lists and weak tags) return an
empty 304 with the same security and cache headers.

The service worker caches only the app shell. Root navigations return its
cached page immediately and revalidate in the background. Changed HTML updates
the shell cache and shows “A new version is available — Reload”; reloading
still checks for unsaved edits. Cache names include the engine version and page
hash; activation removes obsolete shell caches. Other navigations, API, MCP,
OAuth, documents and files are never served by the worker.

`GET /api/v1/meta` uses `Cache-Control: private, no-cache` and
`Vary: Cookie, Authorization`. Its ETag hashes the serialized response and the
authenticated identity, scope and roles, so contract versions, visible labels,
menus and permissions participate in validation. Authentication and metadata
calculation run before a 304 is considered. Never share this cache between users.
The built-in page keeps its latest meta in memory for the current session and
uses default fetch caching, allowing the browser to revalidate on each load.
Custom front-ends can do the same, or retain the body and ETag per authenticated
session, send `If-None-Match`, and reuse that body on 304. Clear retained metadata
when the session changes. Every other `/api/v1/*` response (including errors)
uses `no-store`; data is not available offline.

Lists request only their visible table and phone-card columns with `fields=`; record pages and line editors fetch the full record before opening a form. Reference and user pickers load on first focus or pointer interaction, sharing cached requests. Ref pickers request ids and labels only; large lists offer server search. Filter choices also load lazily, showing a disabled “First 200 shown” option when truncated. Opening a list or read view does not load picker records or people.

## Component helpers and gallery

The `ui` helpers in `ui/index.html` serve production screens and the hidden
component gallery. Component styles are grouped after the tokens and use
`data-ui`; the lower-priority `base` layer retains active shared defaults.

The component families are buttons/icon buttons/links; chips/counters; inputs,
textareas, selects, checkboxes, toggles, files and fields; reference pickers;
cards, banners, toasts, empty states and skeletons; dialogs/sheets and
menus; tables/list items; page headers/toolbars/action bars; and navigation,
segmented controls, avatars, pagers and Load more. Their subparts use the same
component prefixes. Helpers return elements or `{el, ...}` handles; fields
associate labels, hints and errors with their controls (`hideLabel: true` keeps the label for
screen readers only, `.field-label.is-sr`, where the control already says what it is, as a
list's search box). A row of fields with its button (a password change, adding a person, a key)
is `.form-row`: left to right, wrapping, the fields sharing the width; `ui.toolbar` is for a
page's search, filters and actions, which sit at the right. Icons are original inline
SVG paths in `ICONS`, with token-sized CSS dimensions.

Enable the gallery with `localStorage.setItem('keelson.dev','1')`, then visit
`#/_gallery` after signing in. It is absent from the navigation and search
palette. Remove that storage key to disable it. Use its theme switch to inspect
light/dark, and review at 390 and 1440 pixels. Button kinds, sizes, disabled and
loading states, control types, semantic tones and component variants have
examples. Hover/active/focus states are exercised with pointer and keyboard;
the menu opens from its trigger. The picker uses local records and demonstrates
empty and error results without making API requests.

Production overlays use `ui.dialog` and `ui.sheet`, with `ui.confirm`,
`ui.prompt` and `ui.notice` returning promises. Dialogs have labelled titles,
trapped focus, Escape/backdrop dismissal, focus return and inert backgrounds.
Sign-in is non-dismissible and sits above other dialogs. The record, nested,
palette and sign-in layers retain their `ov`, `dl`, `pal` and `si` IDs; documents
use `dv`. The `preview` option keeps component-gallery examples detached.
Dialogs can host a form, an initial focus target and an asynchronous dismissal
guard. Unsaved navigation restores the current hash before awaiting one shared
confirmation; cancellation retains both the form and its address.

`ui.appBanner(id, options|null)` manages the fixed banner stack. Its resize
observer publishes `--banner-stack-h`, keeping `ui.toast` above the stack on
both phone and desktop. Offline banners use the specified `neutral-inverse`
tone. Toasts last four seconds, pause on hover/focus, and have a Close control;
danger toasts stay until dismissed. `--dur-toast` holds the four-second lifetime. The document iframe lives in the scrolling
dialog body. Overlay styles use the layer tokens and existing component classes.

Step 3 replaces native confirmations, the password prompt (now masked, with a
10-character minimum), and the password-change alert (now a toast followed by
sign-in). Leave and delete confirmations and move confirmations use the plan's
wording. Dialog headers add accessible Close controls and titles; confirmations
use Cancel/OK when no specific action label is supplied.

Primitive controls use `--control-h-md` (36) on desktop and `--tap` (44) on
phones; the explicitly specified `sm` button and segmented-control variant uses
`--control-h-sm` (28) on desktop. This follows component sections 3.1 and 3.16
where the step checklist's “every button” shorthand would otherwise conflict.
Phone inputs use `--text-lg`. Hover rules are limited to hover-capable devices;
focus rings and reduced-motion handling use tokens. `--dur-debounce` (300 ms)
is the reference-picker search delay, separate from animation durations.

The automated checks above are strict across the file: no colour or inline-style
allowances remain. Overlay checks also pin the async hash guard and banner
capture helpers. Screenshot, keyboard and screen-reader review remains manual.

Step 4 migrates entity lists and Audit to PageHeader, Toolbar, Table, ListItem,
Empty, Pager/Load more and Skeleton. Filters retain lazy loading and apply
immediately; visible labels, an active count and removable accent chips expose
the current state. The existing `fbtn` selector remains for the review fixture.
Lists show lifecycle tones from `/meta` and keep `humanEnum` labels.

Sortable headers contain buttons with `aria-sort` on the header. Numeric
headers and values align, and cells retain full text/date tooltips. Each record
row has one native record-link Tab stop in its first cell; other cell links
remain clickable but are removed from the Tab sequence. If the first cell
already contains links, an arrow record link precedes them to avoid nested
anchors. Phone lists use semantic lists of ListItem links; Audit retains
labelled stacked cells. The Files page on a phone is a list of compact rows
(`li.rc.fr`, about 88 px each): a file icon, the name (its link is stretched
over the whole row, so a tap anywhere opens it, a PDF in the viewer) and its
version chip; the document type and the record's link (raised above the
stretched link, 44 px tall); then type, size and date in muted text. Table's `tall` option uses table height tokens.

Existing empty-state and paging wording is preserved. Added text comprises
visible “Search this list” and filter labels, “N filters”, active “Label: value”
chips and their “Remove Label: value” accessible names, and the skeleton's
“Loading” accessible label. Empty-state New is secondary so the page retains
one primary action. List errors use the shared error banner or toast.

Step 4 shrinks the inline-style allowance and adds source checks for list
component composition, native row links, sorting and lifecycle chips.
Screenshots and the four-variant keyboard/visual checklist remain reviewer work.

Step 6 migrates navigation to `ui.navItem`, `ui.navGroup`, `ui.segmented`,
`ui.user`, `ui.counter` and `ui.iconButton`. Sidebar/Drawer subparts use the
`nav-search`, `nav-collapse`, and `nav-footer` classes; `nav-tile-icon` gives
fixed-page SVGs a transparent tile. The current item retains a subtle tint
and accent edge, inset from the sidebar. Entity tiles show up to two initials;
fixed pages use the plan's named SVG icons. Counters sit outside the tile's
letters, hide at zero and cap at 99+. Their accessible names include the count.
Nested groups indent equally on desktop and phones, with spaced SVG chevrons.
Fold preferences, the phone's current-group expansion, rail links, permissions,
and routes are preserved. Folded groups remain available in the desktop rail.

The top bar uses three matching ghost IconButtons. Its title stays hidden
while the page heading is visible; `head()` does not set the title. Escape
closes an open drawer and returns focus to Menu. The theme switch uses radio
semantics and arrow-key selection. The signed-in person has an avatar and
access-role chip, retaining additional role text. Release notes retain their
address and open in a new tab. Breadcrumb separators now use SVG chevrons.
The existing `cbtn` hook is retained for the reviewer’s capture script.
Visible navigation labels are unchanged; count-aware accessible labels and
entity initials are updated. Source checks cover icons, navigation composition,
fold state, title behavior, counters, and drawer focus return. The Step 6
four-variant screenshot and keyboard checklist remains reviewer verification.

Step 7 migrates Approvals to cards with linked titles, lifecycle chips, labelled
`dl.meta-list` summaries and a counter beside the heading. Money normalises
negative zero before formatting. Decision controls use danger-secondary for
negative moves and at most one primary per page; confirmation, input, version
and permission handling stay the same.

Notifications use flush cards of `.notice-item` links, with semibold titles,
muted times, an accent dot and hidden “Unread” text for unread items. The push
card follows with the card's `--space-4` margin. Its labelled toggle keeps the
existing permission/subscription requests and browser guidance, disables during
the request, and reports errors through `ui.formError`.

The palette keeps its dialog, focus trap and navigation guard. The input sits
in the padded header, results form a listbox with visible selection, and the
hint sits in the footer. It has no native clear or separate Close button.
Desktop uses `--measure-palette` at 10vh from the top; phones use the full-screen
md dialog. All new styles use existing tokens and section 3.23 components.

Text changes: approval summary field titles are now visible, the “N waiting”
chip becomes a numeric counter, and unread notifications gain hidden “Unread”.
The palette listbox gains the accessible name “Search results”. Existing empty,
push, decision and search guidance wording is preserved. The notification empty
message is split into a title and description. Source checks cover these
components, negative-zero formatting, and retained request/navigation paths.
The four-variant approvals, notifications and palette screenshot checklist
remains reviewer work.

Step 8 migrates Settings, Remote access, Contract, Changes, Assets, Connect,
setup/sign-in and the template picker to shared components. People, keys,
versions and assets have header rows and `cardsOnPhone` tables. People access
selects and labelled role toggles still save immediately; reset passwords retain
the masked prompt. Access descriptions use definition lists inside a card.
Contract and summary controls have visible associated labels. Remote status uses
success/info/danger banners, retaining detached-page polling guards and immediate
token clearing. Changes and asset uploads have no primary action. Remote access also
has a "Sign-in gate" card (plain words from `gate` in the status, shown also when changes
are not allowed here, no header names); `ui/fixtures/capture-gate.js` fakes the status for
four states (gate seen with AI clients past it, seen without, not seen, off and not seen).

Sign-in and setup use non-dismissible sign-in-layer dialogs containing cards and
associated fields, with the local logo and app name above the title. Setup hides
the empty sidebar until account creation succeeds. Template choices remain
keyboard-operable action cards. `card-image` and `file-preview` are Card and File
component subparts; both use existing tokens. Warning chips optionally carry the
alert icon. Connect instructions are grouped in cards.

Text changes are the visible field labels and table headings (Name, Access,
Roles, Actions; Version, Applied at, Applied by, Note; Preview, Title, Used by),
the asset file control's “Choose a file or drop it here” and type/size hint,
and the new “Copy” action. “Copy this key now. It is not shown again.” is split
into the specified banner title “Copy this key now” and text “It is not shown
again.” The key name clears after creation. Logo/app-name text is shown above
auth titles. Existing instructions, errors, permissions, endpoints and navigation
are preserved. Audit already uses the shared components from Step 4.

The final inline-style exceptions are removed. `ui_tests` remains registered in
`main.rs`; Step 8 adds checks for admin tables, key disclosure, auth and remote
guards. The remote token assertion now pins the exact `ui.input` password control
with `autocomplete:'new-password'`. Run `cargo test -p keelson ui_ -j 4`,
`cargo test -p keelson remote_ -j 4`, and the JS parse check. The four-variant
screenshots and interactive label/keyboard review remain reviewer verification.
Step 9 removes unused CSS and all compatibility token aliases, while retaining
classes that still have JS users and the newer read-list, field-row and words-only
sidebar rules. `.empty-note` has no remaining user and is removed. Remaining base
sizes use tokens without changing their values. UI text and JavaScript behaviour
are unchanged. The class and literal-size checks are enabled; full-gallery visual
and interactive verification remains reviewer work.
