# @ossmalaysia/keelson

Contract-driven backend for business apps that AI can extend safely. One
contract file defines data, rules and workflow; one program serves a
grid/form UI, a REST API and an MCP endpoint. AI proposes changes, an admin
approves, the engine enforces.

```bash
npx @ossmalaysia/keelson dev --template crm
```

Opens a local backend at `http://localhost:8080` that reloads `contract.yaml`
on every edit. For a real server:

```bash
npm install -g @ossmalaysia/keelson
```

```bash
keelson serve
```

This package downloads the prebuilt Keelson program for your platform
(Linux x64, macOS, Windows x64) from the matching GitHub release and verifies
its checksum. Documentation: https://github.com/ossmalaysia/keelson
