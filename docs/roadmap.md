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

4. **File attachments on the Cloudflare Worker.** Attachments already work on
   the native program and container; the Worker needs an R2 store. Cleaning up
   files that are no longer attached is also still to do.
5. **Team-based access.** Rules such as "my team's deals", based on teams or
   reporting lines, not only the person's own name and roles.

## Recently done

What each release added is in the [release notes](https://keelson.ossmalaysia.com/releases)
(source: [`release-notes.json`](../release-notes.json)).
