# Security

## Reporting a vulnerability

Please report privately through GitHub: **Security → Report a vulnerability**
on this repository. Do not open a public issue for a suspected vulnerability.
Include what you did, what happened, and the version or commit.

## What to know before exposing Keelson

- Create the admin account on the server machine before publishing it. From
  any other machine, creating the first admin needs the setup code from the
  server console or `keelson-setup-code.txt`.
- Everyone who can sign in sees all records. Roles separate using, building
  and approving; they do not restrict data.
- There is no two-factor sign-in. Five wrong passwords lock that user name
  for a minute.
- `keelson dev` skips sign-in for requests made directly on that machine. Do
  not use it for real data.
- API keys and passwords are stored only as hashes. A key is shown once.

Supported version: the latest release.
