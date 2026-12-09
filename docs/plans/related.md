# Related records and timelines on a record's page (proposed 2026-12-05; approved by the owner 2026-12-06)

## Why
A customer's page shows its fields, its line items and its documents, but not the records that
link to it: its mail, deals, quotations, invoices and activities. The owner wants to see "the
activity that happened for one customer", and the same need appears on other pages: a contact's
interactions, the quotations addressed to a contact, a deal's mail.

Contract option checked first. The record page shows only `part_of` children. Nothing in a
contract can place another entity's list on a page or merge several entities by date. The data
and the filter already exist (`list_records Mail customer=<id>`). The workaround of copying events
into a `part_of` Activity with automations would store a second copy of every mail, which the
owner ruled out: "should not create duplicate copy, should be query or view" (owner, 2026-12-05).

## Core or contract (owner, 2026-12-05)
| Core (Keelson, generic) | Contract (an app, such as a CRM) |
|---|---|
| `related:` on an entity: plain sections and timelines, with their checks | Which sections each page has, e.g. Customer (Contacts, Deals, Unpaid invoices, Conversation), Contact (Quotations for this contact, Interactions), Deal (Conversation) |
| The query over `listing::list`, access filtering, totals, cursor paging | Which link each uses (`attention` vs `sent_to_contact`), filters, sort, titles |
| REST, MCP `related`, meta; change review | Contract test cases: a service manager sees only their customers' items |
| Screen: section cards and the timeline card | |
| Tests, the volume test, the type guide (SKILL.md, spec.md) | |

## What it is
A **section** is a saved query run when the page opens, with nothing stored, like views. The
contract declares sections on an entity. Each section is either a plain list (one entity) or a
timeline (several entities merged by a date).

```yaml
Customer:
  related:
    contacts:  { title: Contacts, entity: Contact, via: customer }
    deals:     { title: Deals, entity: Deal, via: customer, sort: -created_at }
    unpaid:    { title: Unpaid invoices, entity: Invoice, via: customer, where: "status == 'ISSUED'" }
    conversation:
      title: Conversation
      timeline:
        - { entity: Mail,      via: customer, at: at,        title: subject, text: preview, direction: direction }
        - { entity: Quotation, via: customer, at: issued_at, title: number }
        - { entity: Invoice,   via: customer, at: issued_at, title: number }
        - { entity: Activity,  via: customer, at: at,        title: summary }
Contact:
  related:
    quotations: { title: Quotations for this contact, entity: Quotation, via: attention }
    interactions:
      title: Interactions
      timeline:
        - { entity: Mail,     via: contact, at: at, title: subject }
        - { entity: Activity, via: contact, at: at, title: summary }
```

## The language (v1)
- **`via`** names a `ref` field of the listed entity that points at this entity, by name, because
  an entity may link twice (Quotation's `attention` and `sent_to_contact`). Links are direct only;
  no `link.field` paths (the same limit as views). Every ref field is already indexed (SKILL,
  "Indexes"), so each section reads by index.
- **`where`**: an ordinary expression over the listed entity's own fields, exactly true to count.
- **`sort`** for a plain section (default `-created_at`). **`limit`** shown on the page (default 5).
- **A timeline source** has `at` (a date or datetime field of that entity) plus optional
  `title`, `text`, and an enum `direction` to show as in/out. A source item with no `at` is left
  out, and the response says how many were.
- **`keelson validate` checks:**
  - `via` is a ref to this entity;
  - each field exists;
  - `at` is a date or datetime;
  - the expression compiles;
  - section names are unique.
  
  It warns when `where` uses a computed field, because that section is then filtered and counted
  by reading the rows (below).

## Access
Each section goes through `listing::list` with the viewer's own rights, the same reader as lists
and views. That covers row access, field reading, computed fields and the time zone. A section
whose `via`, `where`, `at` or `sort` uses a field or entity the viewer cannot read is left out for
that viewer, and removed from the contract they are served, as views are. A source of a timeline
that the viewer cannot read is dropped from it, and the other sources still show.

## Paging and counting (owner, 2026-12-05: "performance considering", "pagination support")
- **Plain section:** paged like lists, with `limit`, `offset` and `next_offset`. The total is one
  `COUNT(*)` by index, as lists already do (`listing.rs` `exact_page`).
- **Timeline:** paged by **cursor**, because a merged list cannot skip fairly.
  - Each source reads `limit` items older than the cursor: `via = id AND at < cursor` by index,
    then by `id` for ties.
  - They are merged by date and the first `limit` kept.
  - `next_cursor` is the last item's (date, entity, id).
  
  Every page costs the same, and mail arriving while someone scrolls neither repeats nor drops an
  item. The total is the sum of one `COUNT(*)` per source.
- **When counting reads rows:** a role whose access rule is not fully a database condition
  (already handled: the list verifies), and a `where` on a computed field (validate warns).
- **Limits:** default 20 per page, at most 100, the same caps as lists.
- **Page loads:** a record page asks for all its sections in one request (the first page of each).
- **Volume test (opt-in):** one customer with 10,000 mails, where the first page and the 100th
  page take about the same time.

## Doors (screen, REST and MCP see the same)
- `GET /api/v1/records/{Entity}/{id}/related`: the first page of every section the viewer may see,
  with totals.
- `GET /api/v1/records/{Entity}/{id}/related/{section}?limit=&offset=` (plain) or `?limit=&cursor=`
  (timeline).
- MCP `related` with `{entity, id, section?, limit, offset | cursor}`. An agent gets a customer's
  whole story in pages, without asking each entity separately.
- `/api/v1/meta` carries each entity's sections, filtered for the viewer, for the screen and for
  clients.

## Screen
On the record page, after its fields and line items:
- **A plain section** is a card with a table of the first rows (`cardsOnPhone`), its total, and
  "See all", which opens the normal list already filtered (`?via=id`).
- **Expand a row in place**. A row of a plain section whose entity has
  sections of its own gets an arrow. Clicking it loads that record's sections under the row
  (`GET /records/{Entity}/{id}/related`), drawn the same way, one level deep, only when clicked.
  A second click folds them; opening again does not ask the server again (a failed load does).
  Under the row, a plain section listing the page's own entity is left out, so it does not point
  back; timelines stay. Timeline items do not expand.
- **A timeline** is a card of items, newest first: date, kind, title and short text, with in/out
  marked when `direction` is given. Each item opens its record. "Load more" fetches the next page.
- Empty sections say so in one line ("No mail yet").

The screen follows `engine/docs/ui.md` and is checked at 390 and 1280 px, light and dark.

## Change review
Adding, changing or removing a section is reported, along with which roles see it, as views are.

## Not in v1
Two-link paths ("quotations of this contact's customer"), field-by-field edit history in the
timeline (audit events), totals by group (use views), editing from a section, and a section on a
line item's dialog.

## Order
Each core step updates the type guide in the same commit (owner, 2026-12-05): SKILL.md (a
"Related records" section, and the `related` option among the entity options) and spec.md (the
matching section).

1. Core:
   - `related:` and its checks;
   - plain sections and timelines over `listing::list`;
   - the cursor and the counts;
   - REST, MCP and meta;
   - access filtering and change review;
   - tests, including per-role results compared with the reference lists, cursor paging while
     records are added, and the opt-in volume test.
2. Screen: the section and timeline cards.

Built after email sending (owner, 2026-12-05).
