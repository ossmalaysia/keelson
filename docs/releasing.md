# Releasing Keelson

## Every release

1. Set the same version in `Cargo.toml` (`[workspace.package]`) and `npm/package.json`.
2. Merge to `main`.
3. Push a tag `v<version>`, for example `v0.0.2`.

The `build` workflow then:

- builds the program for Linux, Windows and macOS and attaches the files, with
  checksums, to a GitHub Release;
- pushes the container image to `ghcr.io/ossmalaysia/keelson`;
- publishes the `keelson` package to npm, if the `NPM_TOKEN` secret is set.

The workflow refuses to run a release if the tag, Cargo and npm versions differ.

## The npm token (one time, then on expiry)

1. On npmjs.com, signed in as the account that owns the package:
   profile picture → **Access Tokens** → **Generate New Token** →
   **Granular Access Token**.
2. Permissions for packages and scopes: **Read and write**. Packages:
   **All packages** for the first release, because `keelson` does not exist yet.
3. Copy the token. It is shown once.
4. In GitHub: `ossmalaysia/keelson` → **Settings** → **Secrets and variables**
   → **Actions** → **New repository secret**, named `NPM_TOKEN`.

After the first release, replace it with a token limited to the `keelson`
package only.

npm write tokens expire. When this one does, the npm step of a release fails
until the secret is replaced; the GitHub Release and the container image do
not depend on it. Without the secret, the npm step is skipped.
