# Plan: a design system for the built-in screen

Status: done (steps 1–9, 2026-12-03). Keep it as the reference for the components and rules.

**Changed on main after this plan was written (2026-12-03): keep these behaviours when a step touches them.**

- Read view (step 5): already label ABOVE value in a grid: `.rv` (`repeat(auto-fill,minmax(200px,1fr))`), `.rw` item, `.rl` label, `.rd` value, `.rw.full` spans the row (long or multi-line text, files), `details.rsec` for contract `sections` (entity option: `[{title, fields, folded}]`, in `/meta`), "Worked out" before the sections, a read-only dialog widens (`form.wide`) past 6 values. Step 5 renames these into `dl.read-list` etc. but keeps the layout and the sections.
- `humanEnum(s)`: enum codes in capitals shown as words (`OUT_OF_SCOPE` → "Out of scope"), codes of 3 letters or fewer kept (`MYR`); used in read values, list chips, card badges, the status chip and the locked-record note. Chips keep it.
- Top bar (step 6): `#burger` is an SVG icon like `#find`/`#bell`, all three borderless icon buttons; `#top.big` hides `#ttl` while the page's `h2` is on screen (IntersectionObserver in the script); `head()` no longer sets `ttl`.
- Nav (step 6): `.nv.on` is a tinted item with an accent edge (not solid accent); `.sec::before` is a CSS-drawn chevron (A24 partly done).
- Hover tints only under `@media (hover:hover)` (buttons and top bar), so a tap on a phone leaves nothing tinted. Keep this rule for every hover style.
- Phones: `.mob` (More) is centred; `form.page>.acts>.sp` hidden so the buttons share the width (A18 partly done).
- `.table-wrap` and `.rcs` have a bottom margin; `.empty-note` is the padded empty text inside a card; `.er:empty{margin:0}`.
Implementer: a cheaper model, working step by step (section 4). Reviewer: Opus, checking each step against this document and the gallery screenshots (section 5).

The built-in screen (`ui/index.html`, see `docs/ui.md`) is generated from the contract. Every Keelson app gets the same screen, so this plan is about components, not screens of one app. It must stay vendor-neutral and generic. The rules from `docs/ui.md` still hold:

- one file
- plain JS
- inline CSS
- no build step
- no framework
- nothing fetched from the internet: no CDN, no web fonts, no icon fonts

Contents:

0. [The gallery fixture](#0-the-gallery-fixture) (how to run the screen with every component on it)
1. [Audit](#1-audit) (renderer map, then every inconsistency found)
2. [Tokens](#2-tokens)
3. [Components](#3-components)
4. [Migration plan](#4-migration-plan)
5. [Verification](#5-verification)

---

## 0. The gallery fixture

The audit was done by component type, not screen by screen. `ui/fixtures/` holds a small generic contract that makes the screen draw every renderer once or twice. It is the permanent fixture: the implementer re-runs it after every migration step, and the reviewer compares the screenshots.

| File | What it is |
|---|---|
| `ui/fixtures/gallery.yaml` | The contract. It covers:<br>- three declared assets, none uploaded, for Build → Assets: a required image, a documents-only image and a font<br>- `Sample`: every field type (text, long text, email, phone, url, number, money, date, datetime, enum with 5 values, bool, user, ref, file, numbered, role-restricted write), computed money, date and bool values, plus `label`, `list`, `form`, `card` and `page_size: 10`<br>- `Request`: a lifecycle Draft → Submitted (in `lock_states`, an `approval` move, and an `inputs` move with a guard) → Approved → Done, ending in Done (good) or Rejected / Cancelled (bad), with `lock_terminal`, a header + lines (`RequestLine`, `part_of`), rollups, a layout document and a notify automation<br>- `Category`: 210 rows, so the ref picker shows its search box<br>- `Empty`: no rows, for the empty state<br>- nested `menu` groups (Records / Workflow, Lookups) |
| `ui/fixtures/gallery.jsonl` | Seed for `keelson import`, made of 264 records:<br>- 23 `Sample`: one with a very long name, multi-line notes and a file; one with most values empty<br>- 8 `Request`: one per state, plus an un-numbered draft<br>- 23 lines<br>- 210 categories |
| `ui/fixtures/files/note.pdf` | The one attached file |
| `ui/fixtures/capture.js` | The screenshot matrix. It is a Playwright `async (page) => {…}` function, for the Playwright MCP tool `browser_run_code_unsafe`. Set `OUT` and `PASSWORD` at its top. |

### Run it

Run these from `engine/`, with `$T` a fresh temp folder (`T=$(mktemp -d)`). The import copies files into `$T/files`.

```sh
cargo build --release -p keelson          # or use an existing target/release/keelson
K=target/release/keelson
$K validate ui/fixtures/gallery.yaml
$K import --contract ui/fixtures/gallery.yaml --db $T/g.db --files-dir ui/fixtures/files ui/fixtures/gallery.jsonl
# To see the first-run "Create admin account" screen, start serve now, before `user add`.
$K user add --name owner --role owner --roles approver --contract ui/fixtures/gallery.yaml --db $T/g.db   # prints the password
$K serve --contract ui/fixtures/gallery.yaml --db $T/g.db --port 18470
```

The server reads `ui/index.html` from the working directory before falling back to the copy built into the program (`http.rs`). So a server started from `engine/` serves your edited file, and you only need to reload the browser, not rebuild. Check this with `curl -s localhost:18470/ | cmp - ui/index.html`.

Then run `capture.js`, which writes 36 screens at both widths and in both themes. The filter sheet, drawer and More menu are phone-only, and the rail is desktop-only.

Before its loop, it makes the gallery data the screens need:

- it submits `r-7` once, so the bell and the Notifications page have an item
- it proposes one contract change, for the Changes page
- it creates one API key, for the keys table
- it creates one more key from the page, so the one-time "Copy this key now" warning shows

Setup and sign-in are captured by hand: setup before `user add`, sign-in from a private window.

`#main` is the page's scroller (the body is `100dvh`). So for a full-page shot, `capture.js` injects test-only CSS that lets the page grow. In those shots a sticky action bar shows mid-page; that is an artifact of the capture, not a bug.

Afterwards:

1. Stop the server.
2. `rm -r $T`.

Keep the fixture in step with the code:

- When a step renames a selector or removes a function that `capture.js` uses, update `capture.js` in the same commit. The selectors are `.fbtn`, `#burger`, `.cbtn`, `button.mob`, `.pop button`, `.box .rc`, `.box tbody tr`, `#dl`, `#si`, `form.page .hd button`, `form.page .acts button` and `input[placeholder^="Key name"]`. The functions are `offline()`, `showUpdate()` and `flash()`, all called by the banners shot. Step 3 replaces them, so that step must switch the shot to `ui.appBanner(...)` and `ui.toast(...)`.
- Prefer role and label selectors, for example `getByRole('button',{name:'Filter'})`, so the script outlives class renames.

### Screenshots of the current state (before)

They were saved in a scratch folder (not committed). There are 144 files (38 screens) named `<screen>-<390|1440>-<light|dark>.png`. In the audit table below, `X` means `X-*.png` (all four).

`gallery()`, the template picker shown when a workspace has no app yet, cannot be reached with a contract, so it was not captured. Audit it by reading the code.

---

## 1. Audit

### 1.1 Component → renderer map (`ui/index.html`)

| Component | Renderer function(s) | Gallery screen |
|---|---|---|
| List toolbar (title, search, New, filters) | `render()` (bar, `fi`, `canNew`, `choices`) | list-sample |
| Table + cells per type | `render()` → `cell()`, `fmt()`, `day()`, `when()`, `ago()`, `money()`, `fileLink()` | list-sample, list-request-chips |
| Phone list card | `cardSpec()`, `cardOf()`, `cardEl()` | list-sample-390 |
| Filter selects (desktop) / filter sheet (phone) | `render()`, `filterSheet()`, `filterChoices()`, `pick()` | list-filtered, filter-sheet |
| Pager / Load more | `render()` → `body()` | list-pager, list-sample-390 |
| Empty state | `render()` → `body()` (`td.empty` on desktop, `div.empty` on phone) | empty-state, empty-nomatch |
| Record page header, breadcrumbs, Edit | `form()` (`crumbs()`, `.hd`) | record-read |
| Read view rows per type | `form()` view branch → `readVal()` | record-read, record-read-sparse |
| Form fields and inputs per type | `form()` → `fieldInput()`, `pick()`, `refInput()`, `fileInput()`, `stageValues()`, `readValue()`, `localDT()` | form-edit, form-new-errors |
| Ref picker | `refInput()`, `refList()` | form-edit (Category) |
| Moves, locked note, More menu | `form()` (`moves`, `move()`, `.rnote`, `.pop`) | record-lifecycle-draft, record-locked-* , more-menu |
| Move inputs dialog | `askInputs()` (in `#dl`) | dialog-inputs |
| Header + lines | `linesBox()` | record-lifecycle-draft, dialog-line |
| Record dialog (a line) | `form()` with `back` (in `#ov`) | dialog-line |
| Documents box / viewer | `documents()`, `viewDoc()`, `closeDoc()` (`#dv`) | documents-box, documents-viewer |
| Explain | `explain()` | explain |
| Toast | `flash()` | banners-offline-update-toast |
| Banners: offline, update, locked | `offline()` (`#off`), `showUpdate()`, `.rnote` in `form()` | banners-offline-update-toast |
| Nav: sidebar, drawer, rail, item, group, counters | `nav()`, `head()`, `foot()`, inner `item()`/`grp()`, `paintCount()`, `paintInbox()` | nav-drawer, nav-rail, list-sample |
| Search palette | `palette()` | search-palette |
| Approvals card | `approvalsPage()` (`decide()`) | approvals |
| Notification item, push box | `notificationsPage()`, `pushBox()` | notifications |
| Sign-in, setup | `signIn()`, `setupAdmin()`, `field()` | signin, setup |
| Settings, people, keys | `settingsPage()` (local `sel()`, `run()`) | page-settings |
| Remote access | `remotePage()` (local `box()`, `field()`) | page-remote |
| Contract, versions, changes | `contractPage()`, `changesPage()`, `reportBox()` | page-contract, page-changes |
| Assets | `assetsPage()` | page-assets |
| Connect | `connectPage()` | page-connect |
| Audit log | `render()` with `cur==='Audit'` | page-audit |
| Template picker | `gallery()` | (not reachable from a contract) |

### 1.2 Inconsistencies

Measured values come from computed styles in the running page. Contrast is WCAG 2.x relative luminance: 4.5:1 for text, and 3:1 for non-text (WCAG 1.4.11).

| # | Where (component / renderer) | Element | What's wrong | Screens |
|---|---|---|---|---|
| A1 | All primary buttons, active nav item, theme switch | `--accent` | In dark mode, primary is light blue `#6b9bff` with near-black text `#0b1220`. In light mode it is mid blue `#2f6fed` with white text. So the "New / Save / Approve" button changes polarity between themes, and in dark mode it reads like a disabled or secondary pill rather than the main action. | list-sample-1440-dark, form-edit-390-dark, dialog-inputs-1440-dark |
| A2 | Tokens vs brand | `--accent` | The UI accent `#2f6fed` is neither the brand tile `#1848C4` nor the rib `#6599FE` (`brand/README.md`), nor the public site's accent (`#1f4fd1` / dark `#7ea2ff`, `site/public/index.html`). There are three blues for one product. `<meta name=theme-color>` hard-codes a fourth use, `#2f6fed`, outside the tokens, and it ignores dark mode. | all |
| A3 | Inputs, selects, buttons, cards | `--border` | Control edges against the surface are 1.38:1 in light (`#d8dce2` on `#fff`) and 1.40:1 in dark (`#2f353d` on `#181b20`). Both fail 3:1 (WCAG 1.4.11): the edge of an input is the only cue that it is an input. | form-edit, page-settings |
| A4 | Warning text | `--warn` | `#b26a00` on white is 4.24:1, which fails AA. It is used for `.warn`, impact lists in `reportBox()`, "Copy this key now", and `.badge.warn` "missing, required". | page-settings-key-created, page-assets |
| A5 | Counters (bell, Approvals, Notifications, Filter) | `.cnt` | The text colour is `--accent-fg` on `--danger`, a semantic misuse. In dark mode that gives near-black on salmon. `.fbtn .cnt` re-tints the counter to the accent colour. Font weight is 700 in one place and 900 in another (a `<b>` inside a bold parent). | list-sample-390, nav-drawer-390-dark |
| A6 | Every control | height | At 1440 wide:<ul><li>button 34px</li><li>text input 34</li><li>select 33</li><li>date, datetime and file inputs 36</li><li>`button.sm` 26</li><li>theme switch 26</li><li>`.cbtn` 28</li><li>palette input 48</li></ul>There are four heights in one form row (form-edit-1440-light: Due on / Meets at are taller than Phone / Website). At 390 everything is 44, which is fine. | form-edit-1440-light |
| A7 | Bool field | `fieldInput()` case `bool` | It is a bare native 13×13px checkbox under its label (22px on phones), not aligned with the inputs beside it. The control has no text of its own, so it does not say what ticking means. | form-edit-1440-light |
| A8 | Long text | `fieldInput()` default | Every `text` field is a one-line `<input>`, so multi-line notes are cut off while editing (the read view shows them with `pre-wrap`). The only `textarea` style is the contract editor's: monospace, 52vh, max 860px. | form-edit (Long notes) |
| A9 | Ref picker | `refInput()` | With more than 200 records it becomes two unrelated controls: a search `<input>` above a `<select>`.<ul><li>There is no "no matches" message.</li><li>A failed search is swallowed (`catch(e){}`).</li><li>There is no loading state.</li><li>The "Open" link sits in the label row.</li></ul> | form-edit (Category) |
| A10 | File field | `fileInput()` | The native "Choose File / No file chosen" control is unstyled, with its own height (36px). Attached files are a bare link plus a small danger "Remove". There is no drop area and no size or type hint. | form-edit |
| A11 | Chips, badges | `.chip`, `.badge`, `.st`, `.tag` | Four near-identical pill classes with different looks:<ul><li>`.chip`: surface-2 fill, 600 weight</li><li>`.badge` / `.tag`: transparent fill, muted text</li><li>`.st.*`: coloured border</li></ul>All are 19px tall, with a literal 10px radius. No chip carries a tone: Draft, Submitted, Approved, Done, Rejected and Cancelled are all the same grey. | list-request-chips, approvals, page-changes (`.st.proposed`), page-assets (`.badge.warn`) |
| A12 | Locked record | `form()` `.rnote` | "This request is Submitted: only these moves can be made" is a muted paragraph with no icon, no banner and nothing to make it stand out. Terminal locks look the same. | record-locked-waiting, record-locked-terminal |
| A13 | Confirmations | `confirm()` ×9, `prompt()` ×1, `alert()` ×1 | Native browser dialogs are unstyled, ignore dark mode, block the page and cannot show the record name in bold or a danger tone:<ul><li>`confirm()`: `leaveOk`, contract rollback, remote off, remove person, revoke key, restore asset, delete record, move without inputs, approval decision</li><li>`prompt()`: "Reset password" asks for a new password in a plain-text prompt (shown in clear)</li><li>`alert()`: "Password changed"</li></ul> | (not visible in screenshots; see code) |
| A14 | Update bar | `showUpdate()` | It is styled entirely inline (`style:'position:fixed;…z-index:1000;border-radius:8px;padding:8px 12px'`). On phones it overlaps the offline bar `#off`, and both cover the toast `.flash`, so all three sit at the bottom on top of each other. | banners-offline-update-toast-390-light |
| A15 | Inline styles | JS | `wr.style.maxWidth='860px'` (contract versions), role checkboxes `l.style.marginRight/whiteSpace` (settings), `c.style.cursor` (line cards), `style:` strings on the phone empty state, the "No lines yet" note, the empty notifications note and the update bar. | page-settings, empty-state-390 |
| A16 | Moves vs page actions | `form()` acts | Lifecycle moves (Submit, **Cancel**), Documents, Explain, Delete and Close share one row with one look. The move "Cancel" sits beside the page's "Close" and looks like the dialog-dismiss "Cancel". Negative moves (Reject, Cancel) are neutral buttons. The `.stage .mv` CSS is dead: no `.stage` element exists. | record-lifecycle-draft-1440-light |
| A17 | Move inputs dialog | `askInputs()` | The confirm button of a negative move (Reject) is primary blue. The guard's message ("Give a reason") shows at the top, away from the field it concerns, and is not linked to it (`aria-describedby`). | dialog-inputs |
| A18 | Phone action bar | `form()` sticky `.acts` | It holds four buttons of different widths (Approve, Reject, Documents, More). "More" (`.mob`, `inline-flex` without `align-items:center`) has its label top-aligned. In a short dialog the sticky bar floats mid-screen instead of at the bottom. | record-locked-waiting-390-light, dialog-line-390-light |
| A19 | Lines table | `linesBox()` | Number and money cells are right-aligned (`td.num`), but the headers are not given `.num`, so "Qty / Unit price / Line total" are left-aligned over right-aligned figures. The header reads "Request line" (singular title) for a list of lines. | record-lifecycle-draft-1440-light |
| A20 | Money formatting | `money()`, `fmt()` | An empty rollup arrives as `-0.0` and is shown as "-0.00". | list-request-chips, approvals |
| A21 | Approvals card | `approvalsPage()` | The summary values have no labels ("owner -0.00 0"); the field name is only a tooltip. The "3 waiting" chip floats to the far right of a page whose cards stop at 860px. | approvals-1440-light |
| A22 | Notifications | `notificationsPage()` | The list is a `.table-wrap` used as a card. It touches the "On this device" box below it (no gap). Unread is shown only by a 3px accent left border (colour only). | notifications-390-dark |
| A23 | Nav item | `nav()` `.nv.on` | The current page is a full-bleed solid accent bar, the same treatment as the primary button. It competes with the page's real primary action. | list-sample |
| A24 | Nav group | `.sec` | The ▾/▸ fold markers are Unicode text in `::before`. On phones `.sec` becomes `display:flex`, which drops the spaces, so it renders "▸RECORDS". The indent of nested groups is 24px on desktop and missing on phones. | nav-drawer-390-dark |
| A25 | Rail | `html.rail` | Icons are generated initials in grey boxes (C, C, C, A, C, AL…), which cannot be told apart. Search becomes "⌕". Counters overlap the initials. | nav-rail-1440-light |
| A26 | Top bar | `#top` | The burger has a border and surface fill; search and bell are borderless. The burger is the Unicode `&#9776;`; search and bell are SVG. | list-sample-390-light |
| A27 | Icons | everywhere | A mix of Unicode glyphs (☰ « » ⌕ ▾ ▸ ▲ ▼ × › …) and two inline SVGs. Sizes and baselines differ. | list-sample, nav-rail |
| A28 | Search palette | `palette()` | `type=search` shows the browser's own clear "×" as well as a "Close" button. The input's focus ring is clipped by `.pane{overflow:hidden}`, leaving only its bottom edge. The hint and a small Close sit inside the results pane. | search-palette-1440-dark |
| A29 | Settings forms | `settingsPage()` | Inputs use the placeholder as their only label (current or new password, user name, temporary password, key name, contract roles), which fails WCAG 1.3.1 / 3.3.2. The People table has no header row. "Reset password" is small while "Change" and "Add person" are full size in the same box. | page-settings-1440-light |
| A30 | Field patterns | `field()`, `.f`, `remotePage()` `field()` | There are three ways to build a field:<ul><li>sign-in/setup `field()`: a `<label>` with no `for`, so it is not associated</li><li>`.f`: label `for` + control + `.er`</li><li>remote page: the label wraps the control</li></ul>Hints don't exist; errors are `.er` divs with no `aria-describedby` and no `aria-invalid`. | signin, setup, page-remote |
| A31 | Dialog containers | `#ov`, `#dl`, `#si`, `#dv`, `#pal` | None has `role="dialog"`, `aria-modal`, `aria-labelledby`, a focus trap or `inert` on the page behind. Only the palette returns focus on close. On phones every dialog is full-screen, even a two-field confirm. | dialog-inputs, dialog-line |
| A32 | Errors | `.er` | The same class is used for page errors, field errors and dialog messages. Only some carry `role="alert"`. The form-level error `g` renders below the fields, off-screen on phones. Field errors show the server's raw message with the field *key* in backticks ("`name` is required"), not its title ("Name"). Show the field's title; if the API message cannot change, map `err.field` to its title in `fail()`. | form-new-errors |
| A33 | Breadcrumbs (phone) | `.crumbs a` | 44px tall inline-flex links make the trail wrap raggedly, with a large gap before the title. | form-edit-390-dark |
| A34 | Empty state | `render()` | There are two implementations: `td.empty` (desktop) and `div.empty` with an inline `style` (phone). Lines, notifications and approvals each have their own muted `<p>`. | empty-state, empty-nomatch |
| A35 | Loading | `show()`, `openRecord()` | The only loading indicator is the text "Loading…". Load more and pager buttons give no loading state other than `disabled`. There is no skeleton, so content jumps. | (code) |
| A36 | Focus ring | `:focus-visible` | It is 2px `--focus` with offset 2px. Nav items use `-2px`. Rows (`tr tabIndex=0`) and sortable `th` get an outline that is clipped by `.table-wrap{overflow:auto}` and by sticky headers. The palette input is clipped (A28). | focus-input, search-palette (code for rows and th) |
| A37 | Hover / disabled | buttons, `a.btn` | Primary hover is `filter:brightness(1.1)`, not a token. `a.btn` has no hover, disabled or `.sm` style. Disabled is `opacity:.5` on buttons but `opacity:.75` plus a surface-2 fill on inputs: two treatments. A clicked button keeps the hover tint (looks pressed) after a re-render. | list-pager (Previous disabled), explain-1440 (Explain looks pressed) |
| A38 | Literals outside tokens | CSS | Values written directly instead of as tokens:<ul><li>radii 6px (`pre`, `.card img`), 5px (logo), 9px / 10px (counter, pills)</li><li>paddings `6px 10px`, `2px var(--s-2)`, `0 5px`, `10px`</li><li>a 3px unread border</li><li>48px top bar, `280px/85vw` drawer</li><li>max-widths 440 / 640 / 860 / 900 / 960 / 1100 scattered over 10 rules</li><li>z-index 1, 2, 5, 35, 40, 50, 60, 65, 70, 80, 90, 1000</li></ul> | (code) |
| A39 | z-index | overlays | `#dl` and `#dv` are both 60. The update bar (1000) is above the sign-in layer (70), so it can cover a password prompt. The toast (90) is below the update bar. | banners-offline-update-toast |
| A40 | Motion | drawer | `transition:transform .2s` with no `prefers-reduced-motion` rule. | nav-drawer |
| A41 | Desktop filters | `render()` | Filter selects carry their label in the value ("Kind: all"). An active filter is marked only by accent border and text colour (`.filters select.on`), i.e. by colour alone (WCAG 1.4.1). | list-filtered-1440 |
| A42 | Table | `render()` | Truncated cells (`max-width:280px; text-overflow:ellipsis`) have no `title`, so a long record name cannot be read on desktop without opening it. The header is 600 weight in muted colour on surface-2: the lowest-contrast text in the table (4.98:1 light). | list-sample-1440-light |
| A43 | Card container reuse | `.box`, `.ib`, `.rcs`, `.table-wrap` | Four card-like containers with the same border, radius and shadow but different paddings (16 / 12-16 / 0 / 0). `.box .table-wrap` strips the border, giving a card in a card. The lines table sits in a `.box` with its own heading, while the record body above it is not a card. | record-lifecycle-draft |
| A46 | Sign-in, setup | `signIn()`, `setupAdmin()` | Sign-in is a bare form on an empty white or black screen, with no logo or app name. On phones it is full screen. Setup shows the sidebar with nothing in it, and the form has no card. | signin, setup |
| A47 | Tables on phones | settings, contract, assets | People, API keys, versions and assets tables keep their desktop columns on phones, so they scroll sideways inside the card and the Revoke button is cut off at the edge. The versions and keys tables have no header row. | page-settings-key-created-390-light, page-contract |
| A48 | Many primaries | `assetsPage()`, `changesPage()` | Assets shows one primary "Upload" per row (3 in the gallery). Changes uses a primary "Approve and apply" per proposed change. | page-assets, page-changes |
| A49 | Explain values | `explain()` | Results are shown raw (`= 130.857`, `= 2026-02-09`, `= false`) rather than through `fmt()`, unlike every other value on the page. | explain |
| A50 | Key creation | `settingsPage()` | After "Create key", the name field keeps its value and the warning is orange text (A4) under the form, not a banner next to the key. | page-settings-key-created |
| A44 | Theme switch | `foot()` `.seg` | A segmented control built ad hoc; its selected state uses the same solid accent as the primary button and the active nav (A1, A23). It has no `role="radiogroup"` or `aria-pressed`. | list-sample |
| A45 | Documents viewer | `viewDoc()` | Its header bar reuses `.bar` (the page header class) with a scoped override. It mixes "Print" (primary sm), "Open in new tab" (a plain link with `.sm`, which has no meaning on `<a>`) and "Close" (sm). The title repeats itself ("Summary · Open Summary (PDF) (draft)"), because it takes the link text. | documents-viewer |

The 10 findings that matter most, in order:

1. **A1**: primary changes polarity in dark mode.
2. **A3**: control borders fail 3:1 in both themes.
3. **A13**: 11 native dialogs.
4. **A11**: four pill classes, and no status tones.
5. **A16** and **A17**: moves are indistinguishable from page actions, and a negative move gets a primary confirm.
6. **A6** and **A7**: four control heights in one row, and a bare 13px checkbox.
7. **A8**: long text is edited in a one-line input.
8. **A14** and **A39**: banners and toasts overlap; the z-index ladder is broken.
9. **A31** and **A30**: dialogs have no dialog semantics; labels are not associated.
10. **A2** and **A4**: three accent blues and none of them the brand; warning text fails AA.

---

## 2. Tokens

### 2.1 Principles

- **Two layers.** Raw values (`--blue-600`, `--gray-50`…) exist only inside the token block. Components use only semantic tokens (`--color-…`, `--space-…`…). Nothing outside the token block contains a hex value, `rgb()`, or a px value that a token covers.
- **Primary keeps the same polarity in both themes:** a solid blue with white text. Dark mode uses a slightly lighter blue that still passes 4.5:1 with white.
- **The accent is the brand blue.** The brand tile `#1848C4` is the light-theme accent; the brand rib `#6599FE` family gives the dark-theme link and focus colours.
- **The current page in the nav uses a subtle accent** (tinted background, accent text, 3px accent bar). It is not the solid primary.
- **The dark set appears twice**, in `:root[data-theme=dark]` and in the `prefers-color-scheme` block. A test keeps the two identical (5.3). CSS `light-dark()` would remove the copy, but it needs Safari 17.5 or later, and older installed iOS apps would lose all colour, so it is not used.

### 2.2 The token block (replace lines 9–30 of `ui/index.html`)

Mark the block with `/* tokens:start */` and `/* tokens:end */` comments; the tests look for them.

```css
/* tokens:start — the only place colours and raw sizes are written. See docs/ui.md. */
:root{color-scheme:light;
 /* raw palette (never used outside this block) */
 --blue-50:#e8eefc;--blue-600:#1848c4;--blue-700:#133a9e;--blue-300:#8fb3ff;--blue-200:#a9c4ff;--blue-500d:#3164e0;--blue-450d:#3a6be6;--blue-900d:#1b2a4a;
 /* surfaces */
 --color-bg:#f6f7f9;--color-surface:#ffffff;--color-surface-sunken:#f0f2f5;--color-surface-raised:#ffffff;
 --color-overlay:rgba(15,18,23,.45);--color-hover:#eef2fb;--color-selected:var(--blue-50);--color-paper:#ffffff;
 /* text */
 --color-text:#1b1f24;--color-text-muted:#59616e;--color-text-disabled:#8b939f;--color-text-inverse:#f6f7f9;
 /* lines */
 --color-border:#d8dce2;--color-border-input:#868e9b;--color-border-strong:#868e9b;--color-focus:var(--blue-600);
 /* accent / brand */
 --color-accent:var(--blue-600);--color-accent-hover:var(--blue-700);--color-on-accent:#ffffff;
 --color-accent-subtle:var(--blue-50);--color-accent-subtle-text:var(--blue-600);--color-link:var(--blue-600);
 /* semantic: solid (buttons, counters), text (on surface), subtle (chip/banner fill) */
 --color-danger:#b42318;--color-danger-hover:#912018;--color-on-danger:#ffffff;--color-danger-text:#b42318;--color-danger-subtle:#fdecea;
 --color-success:#1a6b2f;--color-success-text:#1a6b2f;--color-success-subtle:#e5f4e9;
 --color-warning:#b26a00;--color-warning-text:#7a4a00;--color-warning-subtle:#fdf1dc;
 --color-info-text:var(--blue-600);--color-info-subtle:var(--blue-50);
 --color-neutral-text:#434b57;--color-neutral-subtle:#eceef2;
 --color-toast-bg:#1b1f24;--color-toast-text:#f6f7f9;
 --shadow-1:0 1px 2px rgba(16,24,40,.06),0 2px 8px rgba(16,24,40,.06);
 --shadow-2:0 4px 12px rgba(16,24,40,.10),0 1px 3px rgba(16,24,40,.08);
 --shadow-3:0 12px 32px rgba(16,24,40,.18),0 2px 6px rgba(16,24,40,.10);
 /* theme-independent tokens (2.4–2.9) */
 --space-0:0;--space-1:4px;--space-2:8px;--space-3:12px;--space-4:16px;--space-5:20px;--space-6:24px;--space-7:32px;--space-8:48px;
 --font:system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;--mono:ui-monospace,Menlo,Consolas,monospace;
 --text-xs:12px;--text-sm:13px;--text-md:14px;--text-lg:16px;--text-xl:20px;--text-2xl:24px;
 --leading-tight:1.25;--leading-normal:1.45;--leading-relaxed:1.6;
 --weight-regular:400;--weight-medium:500;--weight-semibold:600;--weight-bold:700;
 --radius-sm:4px;--radius-md:8px;--radius-lg:12px;--radius-full:999px;
 --control-h-sm:28px;--control-h-md:36px;--control-pad-x:12px;--control-pad-x-sm:8px;--tap:44px;
 --border-w:1px;--focus-w:2px;--focus-offset:2px;
 --icon-sm:16px;--icon-md:20px;--icon-lg:24px;
 --dur-fast:120ms;--dur-base:200ms;--ease-out:cubic-bezier(.2,.8,.2,1);
 --z-base:0;--z-sticky:10;--z-popover:20;--z-drawer-backdrop:35;--z-drawer:40;--z-dialog:50;--z-dialog-nested:60;--z-palette:65;--z-signin:70;--z-banner:80;--z-toast:90;
 --side-w:220px;--rail-w:56px;--topbar-h:48px;--drawer-w:min(280px,85vw);
 --measure-form:440px;--measure-text:860px;--measure-page:1100px;--measure-dialog-wide:960px;--measure-palette:640px;
 --measure-confirm:400px;--measure-panel:400px;--measure-toast:480px;--measure-picker:320px;--measure-cell:280px;--measure-field:260px;--measure-search:280px;
 /* component sizes (section 3 names these; never write the number) */
 --size-dot:6px;--size-check:18px;--size-counter:18px;--size-chip-h:22px;--size-avatar-sm:20px;--size-avatar-md:28px;--size-rail-tile:28px;
 --size-toggle-w:36px;--size-toggle-h:20px;--size-spinner:16px;--size-handle-w:36px;--size-handle-h:4px;--size-list-item:60px;
 --bar-w:3px;--bar-w-lg:4px}
:root[data-theme=dark]{color-scheme:dark;
 --color-bg:#0f1217;--color-surface:#171b21;--color-surface-sunken:#1e232b;--color-surface-raised:#20262f;
 --color-overlay:rgba(0,0,0,.6);--color-hover:#232a34;--color-selected:var(--blue-900d);--color-paper:#ffffff;
 --color-text:#e6e8eb;--color-text-muted:#9ba4b1;--color-text-disabled:#6c7581;--color-text-inverse:#0f1217;
 --color-border:#2e353e;--color-border-input:#646d7a;--color-border-strong:#646d7a;--color-focus:var(--blue-300);
 --color-accent:var(--blue-500d);--color-accent-hover:var(--blue-450d);--color-on-accent:#ffffff;
 --color-accent-subtle:var(--blue-900d);--color-accent-subtle-text:var(--blue-200);--color-link:var(--blue-300);
 --color-danger:#d6362b;--color-danger-hover:#c42f25;--color-on-danger:#ffffff;--color-danger-text:#ff8f87;--color-danger-subtle:#3a1a18;
 --color-success:#2f8f4e;--color-success-text:#6fd38a;--color-success-subtle:#16301f;
 --color-warning:#f0b35a;--color-warning-text:#f3bd66;--color-warning-subtle:#352712;
 --color-info-text:var(--blue-200);--color-info-subtle:var(--blue-900d);
 --color-neutral-text:#c7ccd4;--color-neutral-subtle:#262c35;
 --color-toast-bg:#e6e8eb;--color-toast-text:#0f1217;
 --shadow-1:0 1px 2px rgba(0,0,0,.5),0 4px 12px rgba(0,0,0,.4);
 --shadow-2:0 6px 16px rgba(0,0,0,.5),0 1px 3px rgba(0,0,0,.4);
 --shadow-3:0 16px 40px rgba(0,0,0,.6),0 2px 6px rgba(0,0,0,.5)}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]){ /* EXACT copy of the dark block above (test 5.3 compares them) */ }}
@media (prefers-reduced-motion:reduce){:root{--dur-fast:0ms;--dur-base:0ms}}
/* tokens:end */
```

`--color-border` stays light. It is for dividers, table rules and card edges, which are decorative and so exempt from WCAG 1.4.11. Every control that a person types into or ticks uses `--color-border-input`, which passes 3:1 (A3).

`<meta name=theme-color>` becomes two tags:

- `content="#1848c4" media="(prefers-color-scheme: light)"`
- `content="#171b21" media="(prefers-color-scheme: dark)"`

`meta.app.theme_color`, when a contract gives one, still overrides both (`start()`).

### 2.3 Contrast, verified

These were computed with the WCAG 2.x formula, using the script that produced the audit numbers. Pairs that fail are not allowed.

| Pair | Light | Dark | Need |
|---|---|---|---|
| text on bg | 15.45 | 15.28 | 4.5 |
| text on surface | 16.56 | 14.08 | 4.5 |
| text-muted on bg | 5.83 | 7.45 | 4.5 |
| text-muted on surface | 6.25 | 6.86 | 4.5 |
| text-muted on surface-sunken (table header) | 5.57 | 6.27 | 4.5 |
| on-accent on accent (primary button) | 7.60 | 5.21 | 4.5 |
| on-accent on accent-hover | 9.87 | 4.75 | 4.5 |
| link on bg / surface / sunken | 7.09 / 7.60 / 6.78 | 8.99 / 8.28 / 7.56 | 4.5 |
| on-danger on danger (danger button, counter) | 6.57 | 4.75 | 4.5 |
| on-danger on danger-hover | 8.66 | 5.55 | 4.5 |
| danger-text on surface (error text, danger secondary button) | 6.57 | 7.84 | 4.5 |
| success-text on success-subtle (chip) | 5.79 | 7.69 | 4.5 |
| warning-text on warning-subtle (chip, banner) | 6.69 | 8.47 | 4.5 |
| danger-text on danger-subtle (chip, banner) | 5.75 | 7.11 | 4.5 |
| info-text on info-subtle (chip, banner) | 6.54 | 8.14 | 4.5 |
| neutral-text on neutral-subtle (chip) | 7.59 | 8.71 | 4.5 |
| accent-subtle-text on accent-subtle (current nav item) | 6.54 | 8.14 | 4.5 |
| toast text on toast bg | 15.45 | 15.28 | 4.5 |
| border-input vs surface (non-text) | 3.30 | 3.30 | 3.0 |
| focus vs bg / surface (non-text) | 7.09 / 7.60 | 8.99 / 8.28 | 3.0 |
| accent (dark) vs surface (primary button edge, non-text) | — | 3.32 | 3.0 |
| text-disabled on surface (information only; WCAG exempts disabled text) | 3.10 | 3.70 | — |

For comparison, the current tokens fail as follows:

- `--warn` text on white: 4.24
- `--border` as an input edge: 1.38 light, 1.40 dark

Rules:

- Muted text never goes on a subtle tint.
- Warning text never goes on bg or surface. It goes on `--color-warning-subtle`, or uses `--color-warning-text`.
- `--color-warning` and `--color-success` (solid) are used only for icons and bars, never under or as text. White on dark `--color-success` is 4.07:1, so it must never carry text.

### 2.4 Spacing

| Token | `--space-0` | `-1` | `-2` | `-3` | `-4` | `-5` | `-6` | `-7` | `-8` |
|---|---|---|---|---|---|---|---|---|---|
| px | 0 | 4 | 8 | 12 | 16 | 20 | 24 | 32 | 48 |

Usage:

| Context | Token |
|---|---|
| Gap inside a control group | `-2` |
| Between fields | `-4` |
| Card padding | `-4` (phone `-3`) |
| Between page sections | `-6` |
| Page padding | `-6` (phone `-3`) |
| Empty state | `-8` |

### 2.5 Type

| Role | Size | Line height | Weight |
|---|---|---|---|
| Caption, counter, chip | `--text-xs` 12 | tight | semibold (chip, counter) / regular |
| Label, hint, error, table header, breadcrumbs | `--text-sm` 13 | normal | medium (label), semibold (th) |
| Body, controls, cells | `--text-md` 14 | normal | regular |
| Card title (h3), phone card title, palette input | `--text-lg` 16 | tight | semibold |
| Page title (h2) | `--text-xl` 20 | tight | bold |
| Empty-state title, setup welcome | `--text-2xl` 24 | tight | bold |
| Code, contract editor | `--mono` 13 | relaxed | regular |

Phone inputs stay at 16px (`--text-lg`), so iOS does not zoom on focus. This is a new rule: currently they are 14.

### 2.6 Radius, border, elevation

- **Radius:**
  - `--radius-sm` (4): inputs, buttons, kbd, thumbnails
  - `--radius-md` (8): cards, table wrap, popovers, toast, banner
  - `--radius-lg` (12): dialogs, and the top corners of sheets
  - `--radius-full`: chips, counters, avatars, toggle
- **Elevation:**
  - `--shadow-1`: cards and tables (resting)
  - `--shadow-2`: popover, More menu, ref-picker list, toast, banner stack
  - `--shadow-3`: dialog, sheet, palette, drawer

### 2.7 Motion

| Token | Value | Used for |
|---|---|---|
| `--dur-fast` | 120ms | hover and focus colour |
| `--dur-base` | 200ms | drawer slide, sheet slide-up, dialog fade/scale (0.98→1), toast in/out |

The easing is `--ease-out` throughout. With reduced motion both durations are 0ms (in the token block), and every transition must use them; no literal durations anywhere.

### 2.8 Z-index layers

| Token | Value | Layer |
|---|---|---|
| `--z-sticky` | 10 | sticky `th`, sticky phone action bar |
| `--z-popover` | 20 | More menu, ref-picker list |
| `--z-drawer-backdrop` | 35 | `#bk` |
| `--z-drawer` | 40 | `#side` on phones |
| `--z-dialog` | 50 | `#ov` (record over page) |
| `--z-dialog-nested` | 60 | `#dl` (inputs, confirm, sheet) and `#dv` (document viewer; it never opens over `#dl`) |
| `--z-palette` | 65 | `#pal` |
| `--z-signin` | 70 | `#si`, always above every dialog |
| `--z-banner` | 80 | the fixed bottom banner stack (offline, update) |
| `--z-toast` | 90 | `#toasts`, stacked above the banners, never covering them (5.1) |

Nothing else may set `z-index` except `1` for local stacking inside a component.

### 2.9 Breakpoints

CSS custom properties cannot be used in `@media`, so these are constants written in the media queries and documented here:

| Range | Width | Matches |
|---|---|---|
| phone | `max-width:768px` | JS `mq` |
| desktop | `min-width:769px` | |
| wide | `min-width:1280px` | page measure grows; the read view may use 3 columns |

`--tap` (44) is the minimum touch target on phones. `--control-h-md` (36) applies on desktop.

### 2.10 Old → new

The old names stay as aliases at the end of the token block until step 9 removes them. Each alias has **one** target: the "Alias" column. Where the table lists two new tokens, the alias takes the first. Step 1 patches the few rules that need the second (listed below the table).

| Old | Alias (step 1) → final use |
|---|---|
| `--bg` | `--color-bg` |
| `--surface` | `--color-surface` |
| `--surface-2` | `--color-surface-sunken` |
| `--fg` | `--color-text` |
| `--muted` | `--color-text-muted` |
| `--border` | `--color-border`. Controls move to `--color-border-input` (patched in step 1). |
| `--accent` | `--color-accent` |
| `--accent-fg` | `--color-on-accent`. Counters move to `--color-on-danger` (patched in step 1). |
| `--danger` | `--color-danger-text`. The counter fill moves to `--color-danger` (patched in step 1). |
| `--success` | `--color-success-text` |
| `--warn` | `--color-warning-text` |
| `--focus` | `--color-focus` |
| `--hover` | `--color-hover` |
| `--link` | `--color-link` |
| `--scrim` | `--color-overlay` |
| `--paper` | `--color-paper` |
| `--shadow` | `--shadow-1` |
| `--s-1`…`--s-6` (4, 8, 12, 16, 24, 32) | `--space-1`, `-2`, `-3`, `-4`, `-6`, `-7` (note: `--s-5`=24 → `--space-6`, `--s-6`=32 → `--space-7`) |
| `--r-sm` / `--r-md` | `--radius-sm` / `--radius-md` |
| `--fs-sm` (12) | `--text-xs` (so step 1 changes nothing). Labels, hints, errors and th move to `--text-sm` (13) in step 2 and later. |
| `--fs-md` / `--fs-lg` / `--fs-xl` | `--text-md` / `--text-lg` / `--text-xl` |
| `--side-w`, `--rail-w`, `--tap`, `--font`, `--mono` | unchanged names |

Rules step 1 patches directly, because their alias target is not the final one:

- `button,input,select,textarea`, `.btn`, `.ro`, `.seg`: `border-color:var(--color-border-input)`
- `.cnt`: `background:var(--color-danger);color:var(--color-on-danger)`. `.fbtn .cnt` becomes `background:var(--color-accent);color:var(--color-on-accent)`.
- `.badge.warn`: `color:var(--color-warning-text);background:var(--color-warning-subtle);border-color:transparent`
- `ul.warn`, `p.warn`: `color:var(--color-warning-text)`
- `button.p:hover`: `background:var(--color-accent-hover)` (drop the `filter`)
- `<meta name=theme-color>`: the two tags of 2.2

---

## 3. Components

### 3.0 Conventions

- **One namespace.** `const ui = {…}` sits near the top of the script, after `$`, and every helper below is a method on it. Helpers return DOM elements, or an object `{el, …}` when they need handles, and they never set `style`. Screens call helpers; they do not assemble component markup themselves.
- **Class names.** Lower-case, hyphenated, component-prefixed (`.btn`, `.btn-primary`, `.field-error`). State uses `is-*` (`is-loading`, `is-active`, `is-invalid`). The cryptic short classes (`.p`, `.d`, `.f`, `.er`, `.rc`, `.rt`, `.mut`…) are removed by step 4.9.
- **Icons.** `ui.icon(name, size='md')` returns an inline `<svg viewBox="0 0 24 24" width height aria-hidden="true">` with `fill="currentColor"` and one `<path>`, taken from a small table `ICONS = {name: 'path d'}` in the script.
  - The set: `menu, search, bell, close, chevron-down, chevron-right, chevron-left, more, filter, plus, check, alert, info, lock, external, sort-asc, sort-desc, collapse, expand, file, user, arrow-right`.
  - Draw them as simple geometric paths in the style of the existing search and bell paths.
  - Copy no icon set unless its licence allows it and `NOTICE` records it.
  - No Unicode glyph may be used as an icon.
- **Accessibility baseline.** Every interactive element:
  - is reachable with Tab
  - shows `:focus-visible` (2px `--color-focus`, offset 2px; components inside a scroller use an inset ring, offset −2px)
  - has an accessible name
  - has a touch target ≥ `--tap` on phones

The specs below reference tokens only. Where a px number appears, it is the value of a token in 2.2's component-size group (`--size-*`, `--measure-*`, `--bar-w*`); write the token, never the number. Exempt from the no-literal rule:

- the breakpoint numbers in `@media` (2.9)
- `0` and `1px`
- `em`, `%`, `vh` and `dvh`, and unitless line heights
- `calc()` that combines tokens

### 3.1 Button

- **Anatomy.** `[icon?] label [counter?]` inside `<button class="btn btn-{kind} btn-{size}">`, or an `<a>` with the same classes. A spinner replaces the icon while loading.
- **Kinds:**

| Kind | Look | Used for |
|---|---|---|
| `primary` | `--color-accent` fill, `--color-on-accent` text, hover `--color-accent-hover` | At most **one** per view: the main action (New, Save, Create, the main move, Sign in, Approve) |
| `secondary` (default) | `--color-surface` fill, `--border-w` `--color-border-input` edge, `--color-text` text, hover `--color-hover` | Everything else |
| `ghost` | transparent fill and edge, `--color-text` text, hover `--color-hover` | Toolbar and inline actions (Clear, Mark all read, History, Close in a viewer) |
| `danger` | `--color-danger` fill, `--color-on-danger` text, hover `--color-danger-hover` | The confirm button of a destructive confirmation |
| `danger-secondary` | `--color-surface` fill, `--color-border-input` edge, `--color-danger-text` text | Delete on a form, Remove, Revoke, negative moves (Reject, Cancel…) on the action bar |

- **Sizes:**
  - `md`: height `--control-h-md`, padding-x `--control-pad-x`, `--text-md`, `--weight-medium`
  - `sm`: height `--control-h-sm`, padding-x `--control-pad-x-sm`, `--text-sm`
  - On phones every size has `min-height: var(--tap)`.
- **Common:** `--radius-sm`, gap `--space-2`, `inline-flex`, `align-items:center` (fixes A18), `justify-content:center`, `white-space:nowrap`.
- **States:**
  - hover: as above
  - active: `transform:translateY(1px)`
  - focus-visible: ring
  - disabled: `opacity:.5; cursor:not-allowed`, the same for `<a>` with `aria-disabled="true"` (`pointer-events:none`)
  - loading (`is-loading`): `aria-busy="true"`, the label kept for width, a spinner (a `--size-spinner` CSS border spinner using `--dur-base`, paused under reduced motion), not clickable
- **JS:**

  ```js
  ui.button({ label, kind='secondary', size='md', icon, href, type='button', title, disabled, onClick }) → HTMLElement
  ui.busy(btn, promiseOrFn)
  ```

  `ui.busy` sets loading and disabled while the work runs, then restores. Use it for every async click, replacing the current `run()` and `b.disabled=true` patterns.
- **Replaces:** `button` / `.p` / `.d` / `.sm` defaults, `.btn` / `.btn.p`, `.fbtn`, `.pop button`, `.seg button`, `filter:brightness`.

### 3.2 IconButton

- **Anatomy:** `<button class="btn btn-icon btn-ghost">` with `ui.icon(...)`, plus an optional `ui.counter`.
- **Sizes:** a square of `--control-h-md` (36) on desktop and `--tap` (44) on phones. The icon is `--icon-md`.
- **Accessibility:** `aria-label` is required, and `title` is the same text. A counter adds to the name ("Notifications, 3 unread").
- **JS:** `ui.iconButton({ icon, label, onClick, count, kind='ghost' })`.
- **Replaces:** `#burger` (bordered, ☰), `#find`, `#bell`, `.cbtn` («), the palette Close, the viewer Close. All top-bar buttons look the same (fixes A26).

### 3.3 Link

- **Look:** `--color-link`, underlined. Hover keeps the underline at 2px thickness. Visited is the same colour.
- **Variants:**
  - `.link-quiet`: `--color-text`, underline on hover only, for record names in cards and table cells
  - `.link-external`: adds `ui.icon('external','sm')` and `target=_blank rel=noopener`
- **JS:** `ui.link({ href, label, external, quiet, onClick })`.
- **Replaces:**
  - `a.go` "Open" next to ref labels: becomes an `ui.iconButton('arrow-right')` inside the ref picker
  - links in `cell()`, `readVal()`, `documents()`, `remotePage()`, `connectPage()`

### 3.4 Chip (status) and Badge (count)

- **Chip anatomy:** `<span class="chip chip-{tone}">label</span>`:
  - height `--size-chip-h` (22)
  - padding `0 var(--space-2)`
  - `--radius-full`, `--text-xs`, `--weight-semibold`
  - fill and text per tone (below)
  - no border, except `chip-neutral`, which has a `--color-border` edge
  - an optional leading `--size-dot` (6px) dot in the tone's text colour (`.chip-dot`), always on for lifecycle chips, so the tone is not carried by colour alone together with the text
- **Tones:**

| Tone | Fill | Text |
|---|---|---|
| `neutral` | `--color-neutral-subtle` | `--color-neutral-text` |
| `info` | `--color-info-subtle` | `--color-info-text` |
| `success` | `--color-success-subtle` | `--color-success-text` |
| `warning` | `--color-warning-subtle` | `--color-warning-text` |
| `danger` | `--color-danger-subtle` | `--color-danger-text` |
| `accent` | `--color-accent-subtle` | `--color-accent-subtle-text` |
- **The generic tone rule** (no contract change needed):

  ```js
  ui.toneFor(entity, field, value) → 'neutral'|'info'|'success'|'warning'|'danger'
  ```

  It reads only `/meta`:
  - Not the entity's lifecycle field: an `enum` → `neutral`, `bool` → `neutral`.
  - The lifecycle field, value `v`, checked in this order:
    1. `v` is in `terminal`:
       - It is negative if `v` matches `NEG`, or there is **at least one** transition whose `to` is `v` and **every** such transition has a `name` or `title` matching `NEG`. Negative → `danger`.
       - Otherwise → `success`.
    2. `v === initial` → `neutral` (draft).
    3. `v` is waiting: some transition with `approval` (truthy) has `v` in its `approval.from`, or in its `from` when `approval.from` is absent, **or** `v` is in `lock_states`. Waiting → `warning`.
    4. Anything else → `info` (in progress).
  - `NEG = /^(decline|reject|withdraw|cancel|delete|discard|void|abandon|lose|lost|remove|expire|fail|refuse|deny)/i`. Lift it out of `form()` (where the move ordering uses it) and use it in both places.
  - Gallery check:

    | State | Tone |
    |---|---|
    | Draft | neutral |
    | Submitted | warning |
    | Approved | info |
    | Done | success |
    | Rejected | danger |
    | Cancelled | danger |

  - Optional engine work, **not** part of this UI plan: a contract option `lifecycle.tones: { State: success|warning|danger|info|neutral }`, validated in `display.rs` and passed through `/meta`. `ui.toneFor` would read it first when present. Do it as a separate change if wanted.
- **Chip JS:** `ui.chip({ label, tone='neutral', dot=false, title })`.
- **Badge** (non-status labels: "font", "not in contract", the audience on documents): `ui.chip({tone:'neutral'})`. A warning label ("missing, required") is `tone:'warning'` with the alert icon.
- **Counter:** `<span class="counter">`:
  - min-width and height `--size-counter` (18), padding `0 var(--space-1)`
  - `--radius-full`, `--text-xs`, `--weight-semibold`, `font-variant-numeric:tabular-nums`
  - `--color-danger` fill with `--color-on-danger` text, for unread or waiting items
  - `.counter-accent`: `--color-accent` fill with `--color-on-accent` text, for the active-filter count
  - Above 99 it shows "99+". Hidden when 0.
  - JS: `ui.counter(n, {tone})`, with `.set(n)` on the returned element.
- **Replaces:** `.chip`, `.badge`, `.badge.warn`, `.tag`, `.st.*` (change status: proposed → `info`, applied → `success`, rejected → `danger`, stale → `neutral`), `.cnt`, `.fbtn .cnt`.

### 3.5 Inputs

All text-like controls share `.input`:

- height `--control-h-md` (desktop) or `--tap` (phone)
- padding `0 var(--control-pad-x)`
- `--color-surface` fill, `--border-w` `--color-border-input`, `--radius-sm`
- `--text-md` (phone `--text-lg`), `--color-text`
- placeholder `--color-text-muted`

States:

| State | Look |
|---|---|
| hover | edge `--color-text-muted` |
| focus-visible | ring |
| invalid (`aria-invalid="true"`) | edge `--color-danger-text` |
| disabled | `--color-surface-sunken` fill, `--color-text-disabled` text, `cursor:not-allowed` (one treatment; fixes A37) |
| read-only | sunken fill, normal text |

| Control | Spec | JS | Replaces |
|---|---|---|---|
| Text, email, tel, url, number, password, search | `<input class="input">`. `type=search` hides the native clear button (`::-webkit-search-cancel-button{display:none}`); a ghost clear IconButton is added when needed. Number and money: `inputmode="decimal"`, right-aligned, tabular numbers. Money shows 2 decimals on blur. | `ui.input({ id, type, value, placeholder, inputmode, autocomplete, required, disabled })` | `fieldInput()` default and number/money; every bare `$('input',…)` in settings, remote, contract, setup, sign-in |
| Textarea (long text) | `<textarea class="input textarea">`:<ul><li>min-height 3 lines (`calc(var(--text-md)*var(--leading-normal)*3 + 2*var(--space-2))`)</li><li>padding `var(--space-2) var(--control-pad-x)`</li><li>`resize:vertical`; grows to its content up to 12 lines (sets `rows` on input)</li><li>full width of its field</li></ul>`.textarea-code` (the contract editor) adds `--mono`, `--text-sm`, `--leading-relaxed`, `height:52vh`, `max-width:var(--measure-text)`. | `ui.textarea({ id, value, rows=3, code=false })` | the contract editor's textarea; long-text fields (rule below) |
| Select | `<span class="select-wrap">` with `<select class="input select">` and a positioned `ui.icon('chevron-down')` (`pointer-events:none`, `--color-text-muted`) inside it:<ul><li>`appearance:none`</li><li>padding-right `--space-7`</li><li>same height as `.input` (fixes A6)</li><li>no data-URI background</li></ul> | `ui.select({ id, options:[[value,label]], value, blank=false, blankLabel='' })` | `pick()`, `sel()` in settings |
| Checkbox | A native `<input type=checkbox class="check">` at `--size-check` (18px), with `accent-color:var(--color-accent)`, **always with its text** in a `<label class="check-label">` (gap `--space-2`, min-height `--control-h-md` / `--tap` so it lines up with inputs in the grid). | `ui.checkbox({ id, label, checked, disabled })` | `fieldInput()` bool |
| Toggle | A switch for on/off settings that apply at once: track `--size-toggle-w`×`--size-toggle-h` (36×20), `--radius-full`, off `--color-border-input`, on `--color-accent`, thumb `--color-surface` with `--shadow-1`. `role="switch"`, `aria-checked`. Use it only where the change applies at once: push notifications on/off, and a person's role ticks in People (they save on change). In forms, use Checkbox. | `ui.toggle({ id, label, checked, onChange })` | "Turn on/off notifications" pair in `pushBox()`; the role checkboxes in People (they save on change) |
| Date / datetime | `<input class="input" type=date / datetime-local>`, the same height as text (the native picker is kept). `--color-text` on the calendar indicator via `color-scheme` (already set per theme). | `ui.input({type:'date'})` | `fieldInput()` date/datetime |
| File | A `<label class="file-drop">` wrapping a visually hidden `<input type=file>`:<ul><li>dashed `--color-border-input` edge, `--radius-md`, padding `--space-4`, min-height `--tap`</li><li>text "Choose a file or drop it here" plus a muted hint from `accept` / `max_mb` ("PDF or image, up to 5 MB")</li><li>drag-over: `--color-accent-subtle` fill</li></ul>Attached files are a list of rows: file icon, link, size, and a `danger-secondary sm` "Remove". Keyboard: the label is focusable through the input; Enter/Space opens the picker. | `ui.fileInput({ id, multiple, accept, maxMb, files, onChange }) → {el, input, list}` | `fileInput()`, asset upload buttons |

**Long-text rule** (generic; no contract change). A `text` field renders as a textarea when any of these holds:

- its contract `max` is greater than 200
- its name or title matches `/(note|notes|description|details?|comment|remarks?|address|reason|message|body|summary|instructions?|terms)$/i`
- the current value contains a newline or is longer than 80 characters

Gallery: `notes` → textarea; `name` (max 200) → input; `reject_reason` → textarea in the inputs dialog.

Optional engine work, separate from this plan: a field option `multiline: true`.

### 3.6 Field

- **Anatomy:**

  ```html
  <div class="field">
    <label class="field-label" for=id>Label <span class="field-req" aria-hidden="true">*</span></label>
    (control)
    <p class="field-hint" id=id-hint>…</p>
    <p class="field-error" id=id-err role="alert" hidden>…</p>
  </div>
  ```

  - The control gets `aria-describedby="id-hint id-err"` (only the ids that exist).
  - `required` and `aria-required="true"` when required; the visual `*` is hidden from screen readers.
- **Styling:**
  - label: `--text-sm`, `--weight-medium`, `--color-text` (not muted: labels are content)
  - hint: `--text-sm`, muted
  - error: `--text-sm`, `--color-danger-text`, with `ui.icon('alert','sm')`
  - gaps `--space-1`; between fields `--space-4`
- **Layout:** `.field-grid` is the current `.fl`:
  - `repeat(auto-fill, minmax(var(--measure-field), 1fr))`, gap `--space-4`
  - one column in dialogs and on phones
  - checkbox fields align to the control row
- **States:** `is-invalid` sets `aria-invalid` on the control and shows the error. `ui.field().setError(msg|null)`.
- **Extras:**
  - Read-only, numbered and move-filled fields show as read-only text, not disabled inputs, so they are readable. They currently vanish from the form (`if(!i.disabled)grid.append(w)`); keep that behaviour, but say "Numbered automatically when saved" as a hint on New.
  - The ref field's "Open" moves into the picker (3.7).
- **JS:**

  ```js
  ui.field({ id, label, required, hint, control }) → { el, control, setError }
  ui.formError(container) → { set(msg), clear() }
  ```

  The form-level error box (`ui.formError`) sits **above** the action bar, with `role="alert"`, and the page scrolls it into view (fixes A32).
- **Replaces:** `.f` / `.er` in `form()` and `askInputs()`, sign-in/setup `field()`, the remote page's local `field()`, settings placeholders-as-labels (A29, A30).

### 3.7 RefPicker

One control in every case. It replaces `refInput()`:

- With ≤200 records: a `ui.select`, the same as now. This is the cheap path; keep it.
- With more than 200 (`refMore[E]`): a **combobox**:
  - `<input class="input" role="combobox" aria-expanded aria-controls aria-autocomplete="list">`, showing the chosen record's label
  - a `ui.iconButton('chevron-down')` to open
  - a popover `<ul role="listbox" class="ref-list">` (`--shadow-2`, `--radius-md`, max-height `--measure-picker`, `--z-popover`) with `<li role="option" aria-selected>`
- **Behaviour:**
  - Typing debounces 300ms and calls the list endpoint (`?q=&limit=50&labels=1`), as now.
  - While loading, the list shows `ui.skeleton({lines:3})` and `aria-busy`.
  - With no results: "No {entity} matches “q”".
  - On error, the message shows in the list, in `--color-danger-text`. It is no longer swallowed.
  - Keys: Arrow keys move, Enter picks, Esc closes, Tab leaves (a pick is kept only by Enter or click).
  - A clear button is shown when not required.
  - Beside the control: `ui.iconButton({icon:'arrow-right', label:'Open '+label})`, the old "Open" link.
- **JS:** `ui.refPicker({ id, entity, value, required, disabled, onChange }) → { el, get value() }`. `readValue()` reads `.value`.
- **Replaces:** `refInput()` and `a.go`.

### 3.8 Card

- **Anatomy:** `<section class="card">`, with an optional `.card-header` (h3 `--text-lg` semibold, plus an actions slot), `.card-body` and an optional `.card-footer` (an action row).
- **Look:** `--color-surface`, `--color-border` edge, `--radius-md`, `--shadow-1`, padding `--space-4` (phone `--space-3`). Cards stack with `--space-4` gaps (fixes A22). Max width `--measure-text` unless `card-full`.
- **Variants:**
  - `card-flush`: no padding, for a table or list inside
  - `card-action`: a whole-card button, the template picker (hover edge `--color-accent`)
- **Email card:** a read list for the envelope, attachment sizes and status, plus a warning banner for preview problems. Its `.email-message`, `.email-frame` and `.email-measure` subparts give the sandboxed HTML a white background and size it to its content.
- **Rule:** never put a card in a card. A table inside a card uses `card-flush` or no card.
- **JS:** `ui.card({ title, actions, body, flush, full }) → HTMLElement`.
- **Replaces:** `.box`, `.ib` (approvals), the notification list's `.table-wrap`, the template `.card`, `.inbox`.

### 3.9 ListItem (phone card row) and its list

- **Anatomy** (the current `cardEl()`, tidied):

  ```html
  <a class="list-item" href>
    <span class="list-item-main">
      <span class="list-item-title">…</span>
      <span class="list-item-sub">…</span>
    </span>
    <span class="list-item-side">
      <span class="list-item-amount">…</span>
      chip
    </span>
  </a>
  ```

- **Sizes:**
  - min-height `--size-list-item` (60)
  - padding `--space-2` `--space-3`
  - title `--text-lg` semibold, one line, ellipsis, full text in `title`
  - subtitle `--text-sm` muted, one line
  - amount `--text-md` semibold, tabular
  - the chip uses `ui.toneFor`
- **States:** hover and active `--color-hover`; focus-visible inset ring.
- **Container:** `<div class="list" role="list">` (a `card-flush`), dividers `--color-border`; each item has `role="listitem"`, or is the anchor itself inside an `li`.
- **Lines** (a header's lines on a phone) are the same component as a `<button class="list-item">`. This drops the inline `cursor:pointer` and `role=button` hack.
- **JS:** `ui.listItem({ title, subtitle, amount, chip:{label,tone}, href, onClick }) → HTMLElement`. `cardSpec()` / `cardOf()` stay, as the data step.
- **Replaces:** `.rcs`, `.rc`, `.rm`, `.rt`, `.rs`, `.rr`, `.ra`, and the `cardEl()` markup.

### 3.10 Table

- **Share bar:** `.table-bar` is a decorative cell subpart: width `--share` (runtime percentage, default 0% in tokens), height `--size-handle-h`, fill `--color-accent-subtle`, corners `--radius-sm`, top gap `--space-1`. Summary bars compare only rows in the same currency partition.

- **Anatomy:**

  ```html
  <div class="table-wrap card-flush">
    <table class="table">
      <thead><th scope=col>…</th></thead>
      …
    </table>
  </div>
  ```

- **Cell padding:** `--space-2` `--space-3`. Body `--text-md`; header `--text-sm` semibold muted on `--color-surface-sunken`, sticky (`--z-sticky`).
- **Rows:** dividers `--color-border`; hover `--color-hover`; clickable rows (`table-clickable`) are `cursor:pointer`.
- **Numbers:** `th.num` and `td.num` are right-aligned with tabular numbers. Any column whose field is `number` or `money` gets `num` on **both** th and td (fixes A19 in `linesBox()`).
- **Truncation:** at `max-width:var(--measure-cell)` a cell gets `title` with its full text whenever it is truncated (set from JS when `scrollWidth > clientWidth`, or always for the name column) (A42).
- **Sorting:** a sortable `th` contains a `<button class="th-sort">` with the column title and `ui.icon('sort-asc'|'sort-desc','sm')`. The `th` carries `aria-sort`. This replaces `th tabIndex` and the ▲▼ text.
- **Row keyboard:** a clickable row's **first cell** holds the record link (`a.link-quiet`). That link is the focus target, which gives one tab stop per row with a native link. Remove `tr.tabIndex` and `tr.onkeydown`; the row click remains for the mouse.
- **On phones** a list is never a stacked table. It becomes `ui.listItem`s (already the case for entity lists). Read-only tables (Audit, versions, assets, keys, people) keep the stacked-table pattern `table.cards` with `data-l` labels, restyled with tokens.
- **Empty:** `ui.empty(...)` in a full-width cell (`td.table-empty`), the same component as on phones (A34).
- **JS:**

  ```js
  ui.table({ columns:[{key,title,num,sortable}], rows, cell:(row,col)=>Node, onRowHref, sort, onSort, empty, cardsOnPhone })
    → { el, setRows(rows) }
  ```

- **Replaces:** `render()` table assembly, the `linesBox()` table, the versions, assets, keys and people tables, and `tw()`.

### 3.11 Toolbar (page header) and Bar

- **Page header** `.page-header`:
  - row 1: breadcrumbs (optional)
  - row 2: h2 (`--text-xl` bold, `overflow-wrap:anywhere`) + status chip + a right-aligned actions slot
  - gap `--space-2`; bottom margin `--space-4`
- **List toolbar** `.toolbar`, under the header:
  - search `ui.input({type:'search'})` (width `--measure-search` on desktop, flexible on phones)
  - filters (desktop: `ui.select` with a visible label prefix and an `ui.chip({tone:'accent'})` "N filters" when active; phone: a Filter button with `ui.counter`)
  - spacer, then "Clear" (ghost)
  - gap `--space-2`, wrapping
  - Active filters show as removable chips (`chip-accent` with a close IconButton) in a row under the toolbar, so the state is not carried by colour alone (A41).
- **Action bar** `.action-bar`, for record actions. It has three groups, in order:
  1. **Moves**: the main move primary, the other moves secondary, negative moves `danger-secondary`
  2. **Record tools**: Edit, Documents, Explain (secondary)
  3. **Spacer**, then **Delete** (`danger-secondary`) and **Close/Back** (ghost)
  - The label "Cancel" is never used for dismissing a page. A page says "Close"; an edit form says "Discard changes" (secondary). Only dialogs say "Cancel" (A16).
  - On phones the bar is sticky at the bottom (`--z-sticky`, safe-area padding). It shows at most **two** buttons (the main move or Save, plus "More") at equal widths (`flex:1`); everything else goes into a More menu (3.17). A dialog's sticky bar sticks to the dialog's bottom (the dialog is `display:flex; flex-direction:column` and the body scrolls) (A18).
- **Breadcrumbs:** `<nav class="breadcrumbs" aria-label="Breadcrumb">`, `--text-sm`, links `--color-link`, separator `ui.icon('chevron-right','sm')`, the current item `aria-current="page"`. On phones the links get vertical padding (`--space-2`) instead of `min-height:44px`, so the trail does not wrap raggedly (A33). Put a 44px hit area on the link with a `::after` inset.
- **JS:**

  ```js
  ui.pageHeader({ crumbs, title, chip, actions }) → HTMLElement
  ui.toolbar({ search, filters, actions }) → HTMLElement
  ui.actionBar({ moves, tools, destructive, close }) → HTMLElement
  ```

- **Replaces:** `.bar`, `.hd`, `.crumbs`, `.acts`, `.acts.mp`, `.sp`, `.filters`, `.srow`, `.row` (for control rows, use `.toolbar`), the `.dsk` / `.mob` split.

### 3.12 Sheet (bottom on phone)

- **Anatomy:**
  - `<div class="sheet-backdrop">` with `<div class="sheet" role="dialog" aria-modal="true" aria-labelledby>`
  - inside: `.sheet-header` (h3 + close IconButton), `.sheet-body` (scrolls), `.sheet-footer` (actions)
- **Phones:** anchored to the bottom, full width, `--radius-lg` top corners, max-height 85dvh, slides up (`--dur-base`, `--ease-out`), with a `--size-handle-w`×`--size-handle-h` grab handle (`--color-border-input`, decorative).
- **Desktop:** not used. Filters stay inline in the toolbar (3.11), and anything else that would be a sheet is a `ui.dialog`. `ui.sheet` called at desktop width renders as a `ui.dialog` of size md.
- **Behaviour:** Esc and backdrop click close it; focus is trapped and returned; the page behind is `inert`.
- **JS:** `ui.sheet({ title, body, actions }) → { el, close(), closed:Promise }`.
- **Replaces:** `filterSheet()` markup, `#dl.sh`, `form.sheet`.

### 3.13 Dialog and Confirm

- **Anatomy:**
  - `<div class="dialog-backdrop">` (`--color-overlay`) containing `<div class="dialog" role="dialog" aria-modal="true" aria-labelledby=… aria-describedby=…>`
  - inside: `.dialog-header` (h3 `--text-lg` + close IconButton), `.dialog-body` (scrolls), `.dialog-footer` (actions right-aligned on desktop: Cancel ghost, then the confirm button last; on phones, stacked full-width with the confirm on top)
- **Sizes:**
  - `sm` (`--measure-confirm`, 400): confirmations
  - `md` (`--measure-form`, 440): inputs, single-record forms
  - `lg` (`--measure-dialog-wide`, 960): a record with lines
- **Look:** `--radius-lg`, `--shadow-3`, padding `--space-4`.
- **Phones:** `md` and `lg` are full screen. `sm` stays centred as a card (`width: calc(100% - 2*var(--space-4))`), so a two-button confirm does not take the whole screen (A31).
- **Behaviour:**
  - When opened, focus moves to the first field, or to the confirm button for Confirm.
  - Tab is trapped.
  - Esc and the backdrop close it unless `dismissible:false` (sign-in).
  - On close, focus returns to the opener.
  - The rest of the page gets `inert`.
  - Nested: `--z-dialog` for the first, `--z-dialog-nested` for the second.
- **JS:**

  ```js
  ui.dialog({ title, body, actions, size='md', dismissible=true, layer='dialog' })
    → { el, close(v), result:Promise }

  ui.confirm({ title, message, confirmLabel, tone='primary'|'danger', cancelLabel='Cancel' })
    → Promise<boolean>

  ui.prompt({ title, label, type='text', minLength, hint, confirmLabel })
    → Promise<string|null>   // uses ui.field + ui.input; type 'password' for reset password

  ui.notice({ title, message })
    → Promise<void>          // one OK button; replaces alert()
  ```

- **Required uses** (removes every native dialog, A13):

| Code | Becomes |
|---|---|
| `leaveOk()` | `await ui.confirm({title:'Leave without saving?', confirmLabel:'Leave', tone:'danger'})`. This makes `leaveOk` async, which touches every caller (hashchange, `openUrl`, palette `pickIt`, lines `open1`, sign out, the cancel button, the update Reload). In `hashchange`: revert the hash synchronously with `history.replaceState`, then `if(await leaveOk()) location.hash = target`. Write this step carefully; it is the riskiest in the plan. |
| Delete record (`delFn`) | `confirm({tone:'danger', title:'Delete '+name+'?', message:'This cannot be undone.', confirmLabel:'Delete'})` |
| Move without inputs (`move()`) | `confirm({title:t.title, message:'Move '+name+' to '+t.to+'?', confirmLabel:t.title, tone: NEG.test(t.name\|\|t.title)?'danger':'primary'})` |
| `askInputs()` | `ui.dialog`; its confirm button tone follows the same `NEG` rule (A17), and the guard message goes into `ui.formError` above the footer, while a field error goes on the field. |
| Contract rollback, remote Turn off, remove person, revoke key, restore asset, approval decision (`decide()`) | `confirm()` with the same text as today; tone danger for turn off, remove and revoke |
| Reset password | `ui.prompt({type:'password', label:'New temporary password', minLength:10, hint:'Tell them to change it after signing in.'})` |
| "Password changed" | `ui.toast('Password changed. Sign in again.')`, then the sign-in layer |

- **Replaces:** `#ov`, `#dl`, `#si` containers (keep the ids for the layers), `:is(#ov,#si,#dl) form` styles, `form.wide`, and `askInputs()` markup.

### 3.14 Toast

- **Anatomy:** a single container `<div id="toasts" class="toast-stack" aria-live="polite">`, fixed at the bottom centre at every width. Each toast is `<div class="toast toast-{tone}" role="status">`, with an icon, the message and an optional action button (ghost, inverse).
- **Look:** `--color-toast-bg` fill, `--color-toast-text`, `--radius-md`, `--shadow-2`, padding `--space-2` `--space-4`, max-width `min(var(--measure-toast), calc(100vw - 2*var(--space-4)))`.
- **Tones:** only the icon changes:
  - `info`: check
  - `danger`: alert. Use it for errors that are not tied to a field, after an action outside a form. It gets `role="alert"`.
- **Timing:** 4s (danger: until dismissed). Pause on hover and focus.
- **Placement:** above `--z-banner`. The stack sits **above** the banner stack: its `bottom` is computed from the banner stack's height, via the CSS variable `--banner-stack-h` that `ui.banner` updates.
- **JS:** `ui.toast(message, { tone='info', action:{label,onClick}, timeout })`.
- **Replaces:** `flash()` and `.flash`.

### 3.15 Banner

- **Anatomy:** `<div class="banner banner-{tone}" role="status|alert">`, with an icon, `.banner-title` (semibold), `.banner-text` and an optional action. Fill `--color-{tone}-subtle`, text `--color-{tone}-text`, a `--bar-w-lg` left bar in the tone's text colour, `--radius-md`, padding `--space-3`.
- **Inline banners** (inside the page flow):

| Banner | Tone | Icon | Text |
|---|---|---|---|
| Locked, waiting (`lock_states`) | warning | lock | "Submitted: only these moves can be made." |
| Locked, terminal (`lock_terminal`) | `ui.toneFor` of the state (success or danger) | lock | "Done: this request can no longer be changed." |
| Read-only for this person | neutral | lock | |
| Info notes | info | info | "Additive change", "Copy this key now", … |
| Impact | warning | alert | the impact list in `reportBox()` |

- **Fixed banners** (app level): one bottom-fixed stack `<div id="banners" class="banner-stack">` (`--z-banner`, safe-area padding). Banners stack vertically with `--space-2` gaps:
  - **offline** (tone neutral-inverse: toast colours): "You're offline…"
  - **update available** (info): "A new version is available" plus a "Reload" button
  - The stack sets `--banner-stack-h` on `:root` for the toast stack (A14, A39).
- **JS:** `ui.banner({ tone, title, text, action, icon, id })` returns the element. `ui.appBanner(id, opts|null)` shows or removes a fixed one.
- **Replaces:** `#off`, `showUpdate()` (and its inline style), `.rnote`, `.warn` paragraphs, `.badge.warn`.

### 3.16 Tabs / Segmented control

- **Segmented** (the theme switch): `<div class="segmented" role="radiogroup" aria-label="Theme">` with `<button role="radio" aria-checked>`:
  - height `--control-h-sm` (phone `--tap`)
  - `--radius-sm`, `--color-border-input` edge
  - selected: `--color-accent-subtle` fill, `--color-accent-subtle-text` text, semibold; **not** the solid accent (A44)
  - Arrow keys move the selection.
  - JS: `ui.segmented({ label, options:[[value,label]], value, onChange })`.
- **Tabs:** not needed now. Do not add them.
- **Replaces:** `.seg` in `foot()`.

### 3.17 Menu (More), Drawer, NavItem, NavGroup

- **Menu** (popover):
  - `<div class="menu" role="menu">` with `<button role="menuitem" class="menu-item">` items (min-height `--control-h-md` / `--tap`; `menu-item-danger` uses `--color-danger-text`)
  - `--shadow-2`, `--radius-md`, `--z-popover`, positioned under or over the trigger
  - The trigger is `ui.iconButton({icon:'more', label:'More actions'})` with `aria-haspopup="menu"` and `aria-expanded`.
  - Keys: arrows, Home/End, Esc returns focus to the trigger.
  - JS: `ui.menu({ trigger, items:[{label,onClick,danger,icon}] })`.
  - Replaces: `.pop`, `.mob`.
- **Sidebar / Drawer** `#side`:
  - desktop: width `--side-w`, rail `--rail-w`
  - phone: drawer `--drawer-w`, `--z-drawer`, `--shadow-3`, slides with `--dur-base`; backdrop `#bk` `--color-overlay` at `--z-drawer-backdrop`
  - Escape closes it and returns focus to the burger.
  - The search entry (`.nav-search`) is a secondary button with a search icon, "Search…" and `<kbd>`.
- **NavItem:**
  - `<a class="nav-item" href aria-current?>` containing `ui.icon` (rail and phone; see below), a label span and an optional `ui.counter`
  - height `--control-h-md` (phone `--tap`), padding `0 var(--space-4)`, `--radius-sm` inside a `--space-2` inset (no longer full-bleed)
  - hover `--color-hover`
  - current: `--color-selected` fill, `--color-accent-subtle-text` text, semibold, and a `--bar-w` left bar in `--color-accent` (A23)
- **Icons for nav:**
  - Fixed pages have fixed icons: Approvals check, Notifications bell, Settings user, Remote external, Changes arrow-right, Contract file, Assets file, Connect external, Audit info, Sign out arrow-right, Install plus.
  - Entities keep the current two-letter tile in the rail (`--size-rail-tile`, `--radius-sm`). Every tile has `aria-label` and `title`. A counter sits on the tile's top-right corner, half outside it: `position:absolute; top:calc(-1*var(--space-1)); right:calc(-1*var(--space-1))` inside a `position:relative` tile, so it never covers the letters. This reduces A25 but does not remove it. Per-entity icons would need a contract option and are out of scope.
- **NavGroup:**
  - `<div class="nav-group">` containing `<button class="nav-group-label" aria-expanded aria-controls>` (`--text-xs` uppercase semibold muted, letter-spacing .05em, `ui.icon('chevron-down'|'chevron-right','sm')` before the text with a `--space-1` gap, so no text glyphs (A24)) and `<div class="nav-group-items" id>`
  - Nested groups indent `--space-4` per level on **both** desktop and phones.
- **JS:**

  ```js
  ui.navItem({ label, href, icon, current, count, onClick })
  ui.navGroup({ key, label, open, children }) → HTMLElement
  ```

  `nav()` keeps its logic (tree, fold memory) but builds with these.
- **Replaces:** `.nv`, `.nv i`, `.sec`, `.grp`, `.gi`, `.srch`, `.who`, `#foot`, `.ver`, `.cbtn`.

### 3.18 Avatar / User

- **Anatomy:** `<span class="avatar" aria-hidden="true">AB</span>` (`--size-avatar-md`; `sm` is `--size-avatar-sm`; `--radius-full`, `--color-neutral-subtle` fill, `--color-neutral-text`, `--text-xs` semibold), followed by the name.
- **Used for:** the signed-in person at the top of the menu (`.who`: avatar + name + role chip), `user` field values in read views and table cells (avatar `sm` 20px + name), and the people table.
- **Colours:** none per person (vendor-neutral; no hashing to hues).
- **JS:** `ui.user(name, {size:'sm'|'md', role})`.
- **Replaces:** `.who` text, plain user names in `cell()` and `readVal()` (the user type).

### 3.19 Empty state

- **Anatomy:** `<div class="empty">` with an icon (`--icon-lg`, muted), a title (`--text-lg` semibold), text (muted) and an action (a primary or secondary button). Centred, padding `--space-8` `--space-4`.
- **Variants:**

| Variant | Content |
|---|---|
| no records | "No {title} yet" + New |
| no matches | "Nothing matches" + "Clear search and filters" |
| nothing to do | approvals "Nothing is waiting for your approval", notifications, lines "No lines yet" + Add line |

- **JS:** `ui.empty({ icon, title, text, action })`.
- **Replaces:** `td.empty`, `div.empty` (and its inline style), the lines / notifications / approvals / assets / keys empty paragraphs (A34).

### 3.20 Skeleton / loading

- **Look:** `.skeleton` blocks, `--text-xs` tall, `--radius-sm`, `--color-surface-sunken`. They shimmer using `--dur-base`×6 linear, and are static under reduced motion.
- **Used for:**
  - list: 5 placeholder rows or cards
  - record: title plus 6 label/value rows
  - palette and ref-picker results: 3 lines
- **Containers:** loading containers get `aria-busy="true"`.
- **JS:** `ui.skeleton({ lines=3, kind:'rows'|'cards'|'record' })`.
- **Replaces:** the `$('p',{className:'mut'},'Loading…')` in `show()`, `openRecord()` and `remotePage()` (A35).

### 3.21 Pager / Load more

- **Pager** (desktop): `<nav class="pager" aria-label="Pages">` with a muted range text ("1–10 of 23"), a spacer, then Previous and Next (secondary sm, with chevron icons). While loading, the clicked button gets `ui.busy`.
- **Load more** (phone): range text ("Showing 10 of 23") and a full-width secondary "Load more", with a loading state. After loading, focus moves to the first new item.
- **JS:**

  ```js
  ui.pager({ offset, count, total, onPrev, onNext })
  ui.loadMore({ shown, total, onMore })
  ```

- **Replaces:** the `.pg` assembly in `render().body()`.

### 3.22 Badge counter

See Counter in 3.4. It is the only numeric badge. It is used on the bell, the Notifications and Approvals nav items, the phone Filter button and the Approvals page header (replacing the "3 waiting" chip with the page title "Approvals" + `ui.counter(3)`).

### 3.23 Screen-level fixes the components imply

These are not new components; they are applied while migrating:

| Screen | Change |
|---|---|
| Approvals card (`approvalsPage()`) | `ui.card` with title link + chip (`toneFor`), then a `<dl class="meta-list">` of the summary with **labels** (field title: value, `--text-sm`), then the decision buttons (A21). Money values go through `money()`, which normalises `-0` to `0` (A20: `money(v)` becomes `money(Object.is(v,-0)?0:v)`, and `fmt` uses `money` for money). |
| Notifications (`notificationsPage()`) | `ui.card(flush)` of `.notice-item` rows: title semibold, body, time muted. Unread rows get a dot (`--color-accent`), **semibold** title and "Unread" visually hidden text, not just a border. Then the push card, with a `--space-4` gap (A22). |
| Search palette (`palette()`) | A `ui.dialog` (size md, `--measure-palette`, top-aligned 10vh on desktop, full screen on phones). The input is inside a padded header (so the focus ring is visible, A28), with no native clear. Results are a listbox, and the hint goes in the footer. Remove the separate Close button (Esc, backdrop and the header close IconButton remain). |
| Documents viewer (`viewDoc()`) | `ui.dialog` size lg, with an iframe body. The header holds the title and actions: Print (primary sm), Open in new tab (`ui.link` external), close IconButton (A45). |
| Settings (`settingsPage()`) | Every input via `ui.field` with a visible label (A29). People is a `ui.table` with a header row: Name, Access, Roles, actions. Role ticks are toggles with labels. Reset password goes through `ui.prompt`. API keys: the same pattern. "Who can do what" goes in a card with `<dl>` lists. |
| Remote access (`remotePage()`) | `ui.field` everywhere; the status as a banner (Connected = success, Connecting = info, Not running / problem = danger). |
| Sign-in / setup | `ui.dialog({dismissible:false, layer:'signin'})` and a `ui.card` with `ui.field`s (the labels associated, A30). The logo and app name are shown above the title; setup hides the empty sidebar (A46). |
| Admin tables on phones | People, keys, versions and assets use `ui.table({cardsOnPhone:true})` (stacked label/value rows), so no column is cut off (A47). Each table has a header row. |
| Assets, Changes | One primary per view: Upload/Replace and "Approve and apply" become secondary (A48). The page has no primary, or keeps the first proposed change's approve as the only primary. |
| Explain (`explain()`) | Results go through `fmt()` for the field's type (A49). |
| Settings keys | After "Create key", clear the name field and show the key in a `ui.banner({tone:'warning', title:'Copy this key now', text:'It is not shown again.'})` containing the `pre` and a Copy button (A50). |

---

## 4. Migration plan

### 4.1 Rules (for every step)

1. **Tokens only.** No hex, `rgb()`, `hsl()`, px literal (except `1px` borders via `--border-w` and `0`), or duration outside the token block. The test in 5.3 enforces this.
2. **No inline styles.** No `style=` in HTML strings, no `style:` in `$()` props, no `.style.` assignment, no `cssText`. The only exception is setting a CSS custom property from JS (`el.style.setProperty('--banner-stack-h', …)`), which is how `ui.banner` publishes its height. The test allows `setProperty('--` only.
3. **No one-off classes.** A new class must belong to a component in section 3, or be added to section 3 (and `docs/ui.md`) in the same commit. Screen code composes `ui.*` helpers.
4. **No native dialogs.** No `confirm(`, `alert(` or `prompt(`; `installEvt.prompt()` is allowed.
5. **Behaviour stays.** URLs, API calls, `localStorage` keys and permission logic are unchanged. Any text change is listed in the commit message.
6. **One step per commit.** Each step ends with:
   - the gallery run (5.1, the relevant screens at minimum)
   - `cargo test -p keelson ui_` (5.3)
   - the step's checklist ticked in the commit body
7. **Keep the existing tests passing.** `crates/keelson/src/remote_setup_tests.rs` reads `index.html` and pins these (checked on this branch; `caching_tests.rs` only fetches `/` and pins nothing in the file):
   - `ui_has_the_remote_access_page`:
     - the texts `remotePage`, `/remote-access/login`, `Create and connect`, `Use a temporary link`, `Turn off` and (case-insensitive) "changes can only be made on the computer running keelson"
     - the slice between `async function remotePage()` and `async function settingsPage()` must exist (both declarations in that order, with that exact text), must not contain `console.log(`, and must contain `token.value=''`
   - `remote_review_ui_and_docs`:
     - the exact code `ttl.textContent=n==='Remote'?'Remote access':`
     - the exact code `token=$('input',{type:'password',autocomplete:'new-password'})`. Step 8 changes this line when the token input becomes `ui.input(...)`. In that same commit, update the assertion to the new exact code (same intent: a password input with `autocomplete:'new-password'` for the token), and say so in the commit. Never delete an assertion.

   Run `grep -n "index.html" crates/*/src/*.rs` at the start of each step in case new pins were added.

### 4.2 Steps (in order; each can be tested on its own)

**Step 1: tokens.** Rewrite the token block (2.2), with the `tokens:start` / `tokens:end` markers. Add the old names as aliases at the end of the block, so all existing CSS keeps working. Duplicate the dark block exactly into the `prefers-color-scheme` block. Add the two `theme-color` metas. Add the reduced-motion rule.

- Expected visual change: accent becomes the brand blue, input edges darken, dark primary becomes white-on-blue, and warn text darkens.
- Tests 5.3 (token tests) added now.
- Checklist:
  - [ ] all gallery screens (38 names, 144 files) render with no missing colours (no transparent / default-black text)
  - [ ] the contrast test passes

**Step 2: base and primitives CSS.** Write the CSS for:

- Button (3.1), IconButton, Link
- Chip, Counter
- Input, Textarea, Select, Checkbox, Toggle, File
- Field
- Card, Banner, Toast, Empty, Skeleton
- Dialog, Sheet, Menu
- Table, ListItem
- PageHeader, Toolbar, ActionBar
- NavItem, NavGroup, Segmented, Avatar, Pager

Write it under clearly commented sections, after the tokens. **Old classes stay** for now. Add `ui.icon`, the `ICONS` table and the `ui.*` helpers (sections 3.1–3.22), with no callers yet.

- Add a hidden developer route `#/_gallery` that renders every `ui.*` component in every variant and state on one page. Show it only when `localStorage['keelson.dev']==='1'`; it is not in the menu and not in the palette. This is the component-level gallery; the contract gallery is the screen-level one.
- Checklist:
  - [ ] `#/_gallery` at 390/1440 × light/dark: every variant visible
  - [ ] every button height = `--control-h-md` on desktop and 44 on phones
  - [ ] select, input and date have equal heights
  - [ ] focus ring visible on every control with Tab

**Step 3: overlays.** Implement `ui.dialog`, `ui.confirm`, `ui.prompt`, `ui.notice`, `ui.sheet`, `ui.toast`, `ui.appBanner`, and the layer z-indexes. Replace:

- the 9 `confirm()`, 1 `prompt()` and 1 `alert()` (with the async `leaveOk` change)
- `flash()` → `ui.toast`
- `offline()` and `showUpdate()` → `ui.appBanner`
- `filterSheet()` → `ui.sheet`
- `askInputs()` → `ui.dialog` (tone rule)
- `viewDoc()` → `ui.dialog`
- the `#ov` record dialog → `ui.dialog`
- `palette()` → `ui.dialog`
- `signIn()` → `ui.dialog` (signin layer)

Checklist:

- [ ] `capture.js` log is `[]` (no native dialogs)
- [ ] banners-offline-update-toast: three distinct, non-overlapping layers at 390 and 1440
- [ ] Esc, backdrop, focus trap and focus return work on each overlay
- [ ] leaving a dirty form via the menu, Back, the palette and sign-out asks once, and Cancel keeps the form and the hash

**Step 4: list screen.** `render()` uses:

- `ui.pageHeader` and `ui.toolbar` (filters with visible state chips)
- `ui.table` (sortable header buttons, `num` headers, truncation titles, link-in-first-cell keyboard model)
- `ui.listItem` (cards)
- `ui.empty`, `ui.pager` / `ui.loadMore`, `ui.skeleton`
- `ui.chip` + `ui.toneFor` in `cell()`

Audit (`cur==='Audit'`) uses the same table. Checklist:

- [ ] list-sample, list-filtered, list-pager, list-category, list-request-chips, empty-state, empty-nomatch, filter-sheet: 4 variants each
- [ ] Request chips show the 5 tones as in 3.4
- [ ] Tab through the list: one stop per row, Enter opens

**Step 5: record screen.** `form()`, `readVal()` and `fieldInput()` use:

- `ui.pageHeader` (chip with tone), `ui.banner` for locks, `ui.field`
- the new inputs (long-text rule, checkbox with label, file drop, `ui.refPicker`)
- the read view as a `<dl class="read-list">` (label/value rows, same layout as `.rv`/`.rw`, renamed)
- `ui.actionBar` (move grouping, NEG tone, at most 2 buttons + More on phones), `ui.menu`, `ui.formError`

`linesBox()` uses `ui.card` + `ui.table` / `ui.listItem` + `ui.empty`. `explain()` and `documents()` use `ui.card` + `ui.banner` (info) + links. Checklist:

- [ ] record-read, record-read-sparse, form-edit, form-new-errors, focus-input, record-lifecycle-draft, record-locked-waiting, record-locked-terminal, dialog-inputs, dialog-line, explain, more-menu, documents-box, documents-viewer: 4 variants each
- [ ] Long notes is a textarea showing all lines
- [ ] the Category picker searches, shows "no matches", and handles Esc
- [ ] the "Cancel" move is styled danger-secondary and sits in the moves group, away from Close
- [ ] the phone action bar has ≤2 equal buttons

**Step 6: navigation.** `nav()`, `head()` and `foot()` use `ui.navItem`, `ui.navGroup`, `ui.segmented`, `ui.user`, `ui.counter` and `ui.iconButton` for the top bar and the collapse button. Checklist:

- [ ] nav-drawer, nav-rail, list-sample (sidebar): 4 variants
- [ ] the current item is a subtle highlight, not solid
- [ ] the group chevrons are icons with spacing on phones
- [ ] all three top-bar buttons look the same
- [ ] Esc closes the drawer and focus returns to the burger

**Step 7: inbox, notifications, palette.** Restyle `approvalsPage()`, `notificationsPage()`, `pushBox()` and the palette content as in 3.23. Checklist:

- [ ] approvals, notifications, search-palette: 4 variants
- [ ] no "-0.00"
- [ ] summary values labelled

**Step 8: admin and build screens.** Restyle `settingsPage()`, `remotePage()`, `contractPage()`, `changesPage()` / `reportBox()`, `assetsPage()`, `connectPage()`, `setupAdmin()` and `gallery()` (templates) as in 3.23. Checklist:

- [ ] page-settings, page-remote, page-contract, page-changes, page-assets, page-connect, page-audit, setup, signin: 4 variants
- [ ] every input has a visible associated label (axe or the 5.2 keyboard pass)
- [ ] `remote_setup_tests` pass

**Step 9: remove the old CSS.** Delete the unused old classes:

- `.p`, `.d`, `.sm`, `.f`, `.er`, `.mut`, `.box`
- `.rc*`, `.rv` / `.rw` / `.rl` / `.rd` (if renamed)
- `.chip`'s old rule, `.badge`, `.tag`, `.st`, `.cnt`, `.flash`, `.seg`
- `.nv`, `.sec`, `.grp`, `.gi`, `.srch`, `.who`, `.cbtn`, `.ib*`, `.pop`, `.mob`, `.dsk`, `.fbtn`, `.srow`, `.row`, `.bar`, `.hd`, `.crumbs`

Also delete the token aliases (`--bg` …). Update `docs/ui.md` (the tokens table, the components list, and the "Changing it" rules → section 4.1 rules and the tests). Checklist:

- [ ] the whole gallery passes
- [ ] the "unused class" test (5.3) passes
- [ ] `grep -c` of old token names is 0

### 4.3 Per-screen checklist (use in steps 4–8)

For each screen, at 390×844 and 1440×900, light and dark:

- [ ] Only components from section 3; no inline style; no new class outside section 3.
- [ ] One primary button at most; negative actions use danger-secondary; the dismiss button says Close, Back or Cancel consistently (3.11, 3.13).
- [ ] Control heights equal within a row (36 desktop, 44 phone).
- [ ] Every input has a visible label associated with `for`/`id`; errors are linked with `aria-describedby`.
- [ ] Status chips show the tone from `ui.toneFor`.
- [ ] Empty, loading and error states use `ui.empty`, `ui.skeleton`, `ui.formError` / `ui.toast`.
- [ ] No sideways scroll of the page at 390 (only inside tables).
- [ ] Tab order is logical, the focus ring is always visible, and Esc closes any overlay.
- [ ] Text contrast matches 2.3 (no new colour pairs).

---

## 5. Verification

### 5.1 Screenshot checklist (gallery)

Run `ui/fixtures/capture.js` (section 0) after every step, saving into a step folder (`OUT=/tmp/keelson-ds/step-N/`). It must return `[]`. The reviewer compares step N with the "before" set (the scratch folder above) and with step N−1. Each screen is captured at 390×844 and 1440×900, in light and dark:

| Screen file | Shows (components) | Check |
|---|---|---|
| setup, signin | Dialog (signin layer), Field, Button primary | labels associated; logo; dark primary white-on-blue |
| list-sample | PageHeader, Toolbar, Table (all cell types), ListItem (phone), Pager/Load more, NavItem current, Counter | equal control heights; truncation tooltip; subtle current nav |
| list-filtered | Toolbar active filter chips, Counter on Filter (phone) | state visible without colour |
| list-pager | Pager disabled state | |
| list-request-chips | Chip tones | Draft neutral · Submitted warning · Approved info · Done success · Rejected/Cancelled danger |
| list-category | 210-row lookup list, page_size 25 | |
| empty-state, empty-nomatch | Empty (both variants), same on phone and desktop | |
| filter-sheet (390) | Sheet | handle, header close, sticky footer |
| nav-drawer (390), nav-rail (1440) | Drawer, NavGroup chevrons, rail tiles + counters | no overlap |
| record-read, record-read-sparse | PageHeader, read list per type (email/phone/url links, enum chip, ref link, user avatar, file link, long text wrap), ActionBar | |
| form-edit | Every input type incl. textarea, checkbox with label, ref combobox, file drop | one height per row |
| form-new-errors | Field errors, formError above the bar | |
| focus-input | Focus ring on input | ring fully visible |
| more-menu (390), explain | Menu, Card with details | |
| record-lifecycle-draft | Move group (Submit primary, Cancel danger-secondary), lines Card + Table with `num` headers | |
| record-locked-waiting, record-locked-terminal | Banner warning / tone-of-state with lock icon | |
| dialog-inputs | Dialog md, danger confirm for Reject, formError | |
| dialog-line | Dialog (lg/full-screen), footer at the bottom | |
| documents-box, documents-viewer | Card, Dialog lg with iframe | |
| approvals, notifications | Card, labelled meta list, Counter, unread marker, Toggle | |
| search-palette | Dialog with listbox, visible focus | |
| page-settings, page-remote, page-contract, page-changes, page-assets, page-connect, page-audit | Fields with labels, Tables with headers, Banners, Chips | |
| banners-offline-update-toast | Banner stack + Toast stack | three readable layers, no overlap |
| page-settings-key-created | Warning banner with the new key | not orange text; field cleared |
| page-assets | Chips (warning "missing, required", neutral "font"), table, one primary at most | |
| page-changes | Change status chip (`info` for proposed), report box with an info banner | |

Also open `#/_gallery` (step 2 onward) at both widths and themes, and check every component variant and state is there.

### 5.2 Manual passes (after steps 3, 5 and 9)

- **Contrast:** run the token test (5.3). Spot-check with the browser's contrast picker:
  - chips of all tones
  - muted text on sunken backgrounds
  - placeholder text
  - the current nav item
  - disabled text (information only)
- **Keyboard only** (no mouse), at 1440 and at 390 with an external keyboard:
  1. Sign in.
  2. `/` opens the palette; type "Sam" and pick with arrows and Enter.
  3. Tab through the list: one stop per row, plus the sort buttons; Enter opens a record.
  4. Edit opens the form; Tab through every field; Space ticks the checkbox; open the ref picker with ArrowDown, search, Enter to pick, and Esc closes only the list.
  5. Attach a file with Enter on the drop zone.
  6. Save: the toast is announced.
  7. Move "Reject" on r-2: the dialog takes focus; an empty submit shows the error on the field; Esc closes it and focus returns to the Reject button.
  8. Open "More" with Enter, use the arrows, and Esc.
  9. Open and close the drawer (phone), and fold a nav group with Enter.
  10. Change the theme with the arrow keys.
  11. Open the document viewer and close it with Esc.
  12. Make an edit, then try to leave through the menu: the confirm traps focus, and Cancel stays.
- **Screen reader smoke** (VoiceOver or NVDA):
  - dialogs are announced with their title
  - errors are announced
  - counters are read as part of their button's name
  - sort state is announced
- **Reduced motion:** with `prefers-reduced-motion: reduce` (Playwright `emulateMedia({reducedMotion:'reduce'})`), the drawer, sheet, dialog and toast appear without animation, and skeletons do not shimmer.

### 5.3 Automated checks (Rust tests, `crates/keelson/src/ui_tests.rs`)

Add `mod ui_tests;` beside the existing test modules in `crates/keelson/src/main.rs`. They read `include_str!("../../../ui/index.html")`, like `remote_setup_tests.rs`, and need no server. Each test is a few lines of string and regex work (use plain `str` methods; `regex` is not a dependency of `crates/keelson`, do not add one for this). Add each test in the step named; tests that cannot pass yet are added `#[ignore]` with a note and un-ignored in that step.

| Test | Added | Asserts |
|---|---|---|
| `ui_has_one_token_block` | 1 | `tokens:start` and `tokens:end` each occur exactly once, in that order, inside `<style>`. |
| `ui_colours_only_in_tokens` | 1 (strict from 9) | Outside the token block, no `#[0-9a-fA-F]{3,8}\b` (ignore `&#…;` entities and `#/` routes; match only in the CSS and in JS string literals), no `rgba?(` and no `hsla?(`. Before step 9, allow-list the current offenders by line content and shrink the list each step. |
| `ui_dark_blocks_identical` | 1 | The declarations in `:root[data-theme=dark]{…}` and in `@media (prefers-color-scheme:dark){:root:not([data-theme=light]){…}}` are equal as sorted sets. |
| `ui_tokens_defined` | 1 | Every `var(--name` used anywhere is declared in the token block, or is `--banner-stack-h` (set from JS). |
| `ui_token_contrast` | 1 | Parse the light and dark token values (resolving `var()` inside the block) and check every pair in 2.3 against its threshold with the WCAG formula, so a token edit cannot silently break AA. |
| `ui_no_inline_styles` | 3 (strict from 9) | Inside `<script>`: no `style:` in object literals, no `.style.` except `.style.setProperty('--`, no `cssText`. In the markup: no `style="` attributes. |
| `ui_no_native_dialogs` | 3 | No `confirm(`, `alert(` or `prompt(` that is not preceded by `.`, plus no `window.confirm`. Allowed: `installEvt.prompt()`. |
| `ui_no_unicode_icons` | 6 | None of `☰ « » ⌕ ▾ ▸ ▲ ▼` (and their `\u`/`&#` escapes) appear in the file. `›` and `×` are allowed as text characters only in the `cardOf()` quantity line. |
| `ui_classes_exist` | 9 | Every class name set in JS (`className:'…'`, `classList.add('…')`, `ui.*` helpers' class strings) appears as a selector in the CSS. Every class selector in the CSS is used somewhere, so there are no dead rules such as `.stage .mv`. |
| `ui_no_literal_sizes` | 9 | Outside the token block and outside `@media (…)` conditions: no `\b\d+px\b` except `0px` and `1px`, no `\d+ms` and no `\d+s` in `transition`/`animation`, and no `z-index:` other than `var(--z-…)` or `1`. |
| `gallery_contract_is_valid` | 1 | Loads `ui/fixtures/gallery.yaml` through the same path as `keelson validate` and expects no errors. It also imports `gallery.jsonl` into a temp SQLite database and expects 264 records, so the fixture never rots. Use the helpers in the existing import tests. |

Do not add a pixel-diff test; the screenshot comparison stays a review step. A structural browser test (headless Chrome loading the gallery and asserting no `[style]` attributes in the live DOM, no `role=dialog` without `aria-labelledby`, and equal `offsetHeight` for `.input` / `.select` / `.btn` in a form row) is worth adding later with Playwright in CI. It is out of scope here, because the repository has no browser in CI.

### 5.4 Review protocol (Opus)

For each step's commit:

1. Read the diff against this plan section by section.
2. Run the tests: `cargo test -p keelson ui_`.
3. Run the gallery and compare the step's screens with the previous step.
4. Check the 4.3 checklist on two random screens with the keyboard.

Reject a step that:

- adds a class outside section 3
- writes a raw colour or size outside the tokens
- changes behaviour or text not listed in the commit
- leaves a native dialog
