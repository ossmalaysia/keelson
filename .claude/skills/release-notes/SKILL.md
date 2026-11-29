---
name: release-notes
description: Write Keelson's release notes. Use when a change is merged that users will notice, when preparing a release (bumping the version), or when asked for release notes, a changelog or "what's new". Drafts plain-language entries from merged PRs and git history into release-notes.json, the one source the website's /releases page and each GitHub release are generated from.
---

# Keelson release notes

`release-notes.json` at the repo root is the only place release notes are
written. Never edit `site/public/releases.html` between its markers, the home
page's version note, or a GitHub release's text by hand: they are generated.

- `node scripts/release-notes.mjs` writes the website's release notes and the
  version on the home page.
- `node scripts/release-notes.mjs --check` is what CI runs: it fails if the file
  is invalid, the page is out of date, or `Cargo.toml`'s version has no entry.
- `node scripts/release-notes.mjs --github v0.0.6` prints the GitHub release
  text. The build workflow uses it when it creates the release, and a tag with
  no entry fails the release.

## The file

```json
{
  "next": { "summary": "Merged and tested; included in the next release.", "changes": ["…"] },
  "releases": [
    { "version": "0.0.5", "date": "2026-11-29", "summary": "One sentence: what this release gives people.", "changes": ["…", "…"] }
  ]
}
```

Newest release first. `next` holds what is merged on `main` but not released;
leave it out when there is nothing. Text may use `` `code` ``, `**bold**` and
`[text](https://…)`, nothing else.

## Adding what was merged (to `next`)

1. Find what changed since the last release:
   `git describe --tags --abbrev=0` for the last tag, then
   `git log --no-merges --format='%h %s%n%b' <tag>..main` and, for the PRs,
   `gh pr list --state merged --base main --search "merged:>=<tag date>" --json number,title,body`.
2. Keep only what a user, an admin or a developer building on Keelson would
   notice: new features, changed behaviour, fixes to things people hit,
   install and update changes. Leave out refactors, CI, tests, the website,
   the demo and docs-only changes, unless they change how people install or use
   Keelson.
3. Write each change as one item in plain words (the house style: short,
   direct, no marketing):
   - Lead with what people can now do, or what no longer goes wrong:
     "`keelson update` replaces the program with the latest release", not
     "Added update command".
   - Name the command, field type or option in `code` so people can find it.
   - Bold a few words at the start only when a release has several big items.
   - Give a number only when it was measured, and say where it came from.
   - No PR numbers, commit hashes or internal names; no "we".
4. Run `node scripts/release-notes.mjs`, then `--check`, and commit the JSON and
   the generated page together.

## Preparing a release

1. Pick the version and set it in `Cargo.toml`, `Cargo.lock` (the workspace
   crates) and `npm/package.json` (docs/releasing.md).
2. Move `next` into a new first entry of `releases`: that `version`, today's
   `date`, a one-sentence `summary` of what the release gives people, and its
   `changes`. Remove `next`, or leave it with what is not in this release.
3. Run `node scripts/release-notes.mjs` and `--check`, and print
   `--github v<version>` to read the GitHub text once.
4. Show the person the new entry before the release PR is merged. Release
   notes are public: they publish on the website as soon as `main` deploys,
   and on GitHub when the tag is pushed.

## Fixing an entry already released

Edit it in the JSON, regenerate, and update the GitHub release too:
`node scripts/release-notes.mjs --github v0.0.5 > notes.md && gh release edit v0.0.5 --notes-file notes.md`.
Ask before editing a published GitHub release.
