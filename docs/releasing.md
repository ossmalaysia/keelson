# Releasing Keelson

## Every release

1. Set the same version in `Cargo.toml` (`[workspace.package]`) and `npm/package.json`.
2. Merge to `main`.
3. Push a tag `v<version>`, for example `v0.0.2`.

The `build` workflow then:

- builds the program for Linux, Windows and macOS and attaches the files, with
  checksums, to a GitHub Release;
- pushes the container image to `ghcr.io/ossmalaysia/keelson`;
- publishes the `keelson` package to npm.

The workflow refuses to run a release if the tag, Cargo and npm versions differ.

## npm without a stored token (trusted publishing)

npm can trust this repository's workflow directly, so no npm token is kept in
GitHub ([npm: trusted publishers](https://docs.npmjs.com/trusted-publishers)).
It is configured on the package's own settings page, so the package has to
exist first.

### One-time: the first publish

Do the first publish by hand, from a machine where you are signed in to npm.
The tag for that version must already be released, because the package
downloads the program from the GitHub Release.

```bash
npm login
```

```bash
cd npm && npm publish --access public
```

(The `npm` job of that first tagged run will fail, because nothing lets it
publish yet. That is expected; the GitHub Release and the container image do
not depend on it.)

### One-time: trust the workflow

On npmjs.com open the `keelson` package → **Settings** → **Trusted Publisher**
→ **GitHub Actions**, and enter:

| Field | Value |
|---|---|
| Organization or user | `ossmalaysia` |
| Repository | `keelson` |
| Workflow filename | `build.yml` |
| Environment name | leave empty |

npm does not check these when you save; a mistake only shows at the next
publish. A new trusted publisher must complete a first successful publish
within two days, so set it up shortly before the next release.

Then, under **Publishing access**, choose **Require two-factor authentication
and disallow tokens**, so nothing but this workflow (or you, signed in) can
publish.

From then on a tagged release publishes to npm by itself.

### Notes

- Trusted publishing works only on GitHub-hosted runners, which this workflow uses.
- It needs Node 22.14 or newer and npm 11.5.1 or newer; the workflow picks the
  newest Node on the runner and updates npm before publishing.
- If you ever prefer a token instead, add a repository secret named
  `NPM_TOKEN` and the workflow will use it.
