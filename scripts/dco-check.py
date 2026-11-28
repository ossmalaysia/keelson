#!/usr/bin/env python3
"""Fail if a pull request commit lacks a DCO sign-off.

Reads the JSON list from `gh api repos/<repo>/pulls/<n>/commits --paginate --slurp`
on stdin. Commits made before DCO was adopted (DCO_START) are not checked.
"""
import json, re, sys

DCO_START = "2026-11-29T00:00:00Z"  # DCO adopted 28 Nov 2026

pages = json.load(sys.stdin)
commits = [c for page in pages for c in page] if pages and isinstance(pages[0], list) else pages
missing = []
for c in commits:
    info = c["commit"]
    if info["author"]["date"] < DCO_START:
        continue
    if len(c.get("parents", [])) > 1:
        continue  # merge commits carry no new work
    if not re.search(r"^Signed-off-by: .+ <.+@.+>\s*$", info["message"], re.M):
        missing.append(f'{c["sha"][:9]}  {info["message"].splitlines()[0]}')
if missing:
    print("These commits have no `Signed-off-by:` line (see CONTRIBUTING.md):")
    for m in missing:
        print("  " + m)
    print("\nFix: git rebase --signoff <base> && git push --force-with-lease")
    sys.exit(1)
print(f"DCO: {len(commits)} commit(s) checked, all signed off or made before adoption")
