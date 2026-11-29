# Roadmap

What we are considering next. These are possible items, not commitments: no
dates, and the order can change with feedback. Open an issue to tell us which
matters most to you.

## Next

1. **Easier contract editing.** Pick a field type from a list instead of
   typing it, autocomplete for entities, fields, roles and lifecycle states as
   you type, and errors shown on the line before you propose the change.
2. **Two-factor sign-in and password reset by email.** For workspaces that are
   reachable from the internet, such as a Cloudflare Worker.
3. **Automations and webhooks.** Run a step or call another system when a
   record is created or moves to a new stage, for example notify the sales
   manager when a deal is won.

## Later

4. **File attachments** on records: quotes, contracts, photos.
5. **Team-based access.** Rules such as "my team's deals", based on teams or
   reporting lines, not only the person's own name and roles.

## Recently done

- 0.0.5: installers make `keelson` usable straight after installing (same PowerShell window on Windows; PATH saved in the shell startup file on macOS and Linux).
- 0.0.4: indexes generated from the contract (links, unique, searchable and lifecycle fields, and `index: true`); sorted, paged lists.
- 0.0.3: email, phone and url field types; CRM template 1.1.0 with labels; field labels in the portal.
- 0.0.2: deploy to Cloudflare from the release with only Node.js; npm
  publishing through trusted publishing.
- 0.0.1: first release. Program for Windows, macOS and Linux, container image,
  Cloudflare Worker build, PostgreSQL, roles, OAuth sign-in for AI clients,
  change approval with rollback.
