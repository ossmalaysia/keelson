# Releasing Keelson

## Every release

1. Set the same version in `Cargo.toml` (`[workspace.package]`) and `npm/package.json`.
2. Merge to `main`.
3. Push a tag `v<version>`, for example `v0.0.2`.

The `build` workflow then:

- builds the program for Linux, Windows and macOS and attaches the files, with
  checksums, to a GitHub Release;
- attaches `keelson-worker.tar.gz` and `keelson-worker.zip`: the Cloudflare
  Worker, already built, so it can be deployed without Rust;
- pushes the container image to `ghcr.io/ossmalaysia/keelson`;
- publishes `@ossmalaysia/keelson` to npm.

The workflow refuses to run a release if the tag, Cargo and npm versions differ.

## npm publishing

npm publishing uses npm trusted publishing: no token is stored in GitHub. On
npmjs.com, the package `@ossmalaysia/keelson` → **Settings** → **Trusted
publishing** names the GitHub repository `ossmalaysia/keelson` and the workflow
`build.yml`. The `npm` job asks GitHub for a short-lived OIDC token
(`id-token: write`) and npm exchanges it for a one-time publish credential.

If the repository or workflow file is renamed, update the trusted publisher on
npmjs.com first, or the npm step of the next release fails. The GitHub Release
and the container image do not depend on it.
