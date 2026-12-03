# The admin screen

The admin screen is the web page you get at `/` when you open a Keelson server: sign in, browse and edit records, review changes, read the contract, connect an AI client, manage people and keys.

It is one file, `ui/index.html`, with its styles and script inline. The server embeds it in the program (`include_str!`) and serves it as is, so the same file runs in the binary, the container and the Cloudflare Worker. There is no framework, no build step and nothing fetched from the internet (no CDN, no web fonts), so it works offline and inside a Worker. Keep it that way: Keelson is a backend, and this screen is the built-in way to look after it, not a product front-end.

## Design tokens

Every colour, size and gap comes from a CSS custom property declared at the top of the `<style>`. There are two colour sets: light in `:root`, dark in `:root[data-theme=dark]` and, repeated, inside `@media (prefers-color-scheme:dark){:root:not([data-theme=light])...}` so that with no stored choice the page follows the operating system.

| Token | Used for |
|---|---|
| `--bg` | Page background |
| `--surface` | Cards, tables, sidebar, dialog, inputs |
| `--surface-2` | Table header, code blocks, quiet fills |
| `--fg` | Main text |
| `--muted` | Secondary text, labels, badges |
| `--border` | Every line and outline |
| `--accent`, `--accent-fg` | Primary buttons, the selected menu item, and the text on them |
| `--danger` | Errors and destructive buttons |
| `--success` | Applied status |
| `--warn` | Warnings and impact notes |
| `--focus` | Keyboard focus ring |
| `--hover` | Hovered rows, items and buttons |
| `--link` | All links, including links inside table cells |
| `--scrim` | Dim layer behind the dialog and the phone menu |
| `--paper` | Fixed white behind template preview pictures |
| `--shadow` | Card and table shadow |
| `--s-1` to `--s-6` | Spacing: 4, 8, 12, 16, 24, 32 px |
| `--r-sm`, `--r-md` | Corner radius |
| `--fs-sm`, `--fs-md`, `--fs-lg`, `--fs-xl` | Font sizes: 12, 14, 16, 20 px |
| `--side-w`, `--rail-w` | Menu width, and its width when collapsed |
| `--tap` | Minimum touch target on phones |
| `--font`, `--mono` | Text and code font stacks |

## Components

Built from tokens only, and reused everywhere:

- Buttons: `button` is the default, `.p` primary, `.d` danger, `.sm` small.
- Inputs: `input`, `select` and `textarea` share one look. A form field is `.f` with a `label`, the control and an `.er` line for the error.
- Read view: `.rv` is the value grid; each `.rw` item has a muted `.rl` label above its `.rd` value. `.full` spans the grid for long text and files; `details.rsec` groups a section with a folding summary.
- `.box` is a card for a block of content. `.card` is the clickable card on the template picker.
- `.table-wrap` is the card a table sits in. It scrolls sideways on narrow screens; with `.tall` it also scrolls up and down and the header row stays put. `.clk` on the table makes rows and headers clickable.
- Badges: `.badge`, `.tag`, and `.st` for change status (`.st.proposed`, `.applied`, `.rejected`, `.stale`).
- `.bar` is the page header: title, search, New. `.pg` (with `.acts`) is the pager.
- Menu: `.nv` is a menu item, `.sec` a section label that folds its group (`.grp`, `.gi`), `.seg` the theme switch.
- Other: `.mut` muted text, `.warn`, `.row` a wrapping row of controls, `.acts` a row of buttons with `.sp` as the spacer, `#ov` the dialog backdrop.

## Preferences

Saved in the browser's `localStorage`. Every access is wrapped in `try/catch`, so a browser that blocks storage still works.

| Key | Values | Meaning |
|---|---|---|
| `keelson.theme` | `system`, `light`, `dark` | Theme. `system` (or nothing) follows the operating system |
| `keelson.menu` | `rail`, `full` | Desktop menu collapsed to a narrow rail, or full |
| `keelson.fold` | JSON, for example `{"build":1}` | Which menu groups are folded |

A small script in `<head>` sets `data-theme` and the rail before the page paints, so there is no flash of the wrong theme.

## Phones

At 768 px wide or less the menu leaves the page and becomes a drawer. A top bar shows the app name and a menu button; tapping a menu item, the dimmed backdrop or Escape closes it. Content uses the full width, the search box takes its own row, tables scroll sideways inside their card, the record dialog fills the screen, and controls are at least 40 px tall. The rail and the collapse button are desktop only. Lists turn into a stack of cards (each cell labelled with its column through `data-l`), a record's buttons stay at the bottom of the screen while it scrolls, and tap targets are at least 44 px (`--tap`).

## Addresses, search and records

- Every screen has an address, so a link can be shared and Back works: `#/Customer` (a list; `?q=`, `sort=`, `offset=` and `field=value` filters are kept in it), `#/Customer/<id>` (one record on its own page), `#/Customer/new`, `#/Approvals` (the approval inbox, `GET /api/v1/inbox`), and `#/Notifications`, `#/Settings` and the other pages. `hashchange` is the one way a screen opens (`route()`).
- The menu is `/meta`'s `menu` tree: groups inside groups, each folding (remembered in `keelson.fold`); the order is the engine's, never worked out here.
- Search and go to: `/` or Ctrl/Cmd+K (or the search box at the top of the menu, and the magnifier on phones) opens a box that matches menu entries by name and records anywhere through `GET /api/v1/search`.
- Lists: choices show as chips, numbers line up on the right, dates are written the reader's way (a datetime at midnight as a date; when a record was made or changed as "5 minutes ago"), and a row of filters offers each column that is a choice, yes/no, a person or a link to a short list (the list endpoint's own `?field=value`). An empty list says so and offers New; an empty search offers to clear it.
- A record's page shows its stage and a button for each move the person may make (from `/meta`: `allowed`, and each move's `title`); a move that asks for fields (`inputs`) asks in a dialog, and the server's message (a guard) is shown there. Locked records say why. Leaving a page with changes not saved asks first. Lines open over their header.

## Installed app

`/manifest.webmanifest` and `/sw.js` (see `crates/keelson-core/src/pwa.rs` and `ui/sw.js`) make the screen installable. The service worker keeps only the page and its icons; it never answers for `/api/`, `/mcp`, `/oauth/`, documents or files. Without a connection the page says so (`#off`) instead of showing anything kept. Sign-in has its own layer (`#si`), so a session that ends mid-edit asks for the password over the open form instead of replacing it.

## Changing it

- Use tokens. Do not write a colour, a spacing or a font size as a literal when a token exists. If you need a new colour, add a token to all three colour blocks (light, dark, and the `prefers-color-scheme` copy) and use that.
- No hex or `rgb()` colours outside the token blocks. A quick check: `grep -nE "#[0-9a-fA-F]{3,8}\b" ui/index.html` should only match lines inside the tokens.
- Keep it one file, with no framework, build step or external resource.
- Reuse the component classes before adding a new one.
- Before you finish, look at it in light and dark, with the menu full and collapsed, and at 375 px wide. There must be no sideways scroll on the page itself, only inside tables.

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
