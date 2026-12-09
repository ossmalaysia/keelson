# Run Keelson locally and expose it through Cloudflare

Checked against Cloudflare and Claude documentation on 2026-11-27. Source URLs are inline. "Not confirmed" means the docs do not state it; test before relying on it.

**Shortcut:** `keelson serve --tunnel quick` (or `--tunnel <token>` for a named tunnel) runs and supervises `cloudflared` for you, and `--trust-proxy` records real client addresses. See [remote-access.md](remote-access.md). The manual steps below still apply for the dashboard side.

## Security position (read first)

- **Create the admin account before starting any tunnel.** The first account on a new server is its admin. Created on the server machine it needs nothing extra; from any other address Keelson also demands the setup code printed in its console, so a stranger who finds the URL first cannot claim it. Do it locally first anyway.
- **Decide who sees what before you publish.** Without `roles` and `access` rules in the contract, everyone who can sign in sees all records. See the README section on roles.
- A published tunnel hostname is public by default: "Anyone on the Internet can reach a published application" unless an Access application restricts it ([Cloudflare: create a tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/get-started/create-remote-tunnel/)). Keelson's own sign-in is then the only gate, so use strong passwords. There is no two-factor sign-in yet. Wrong passwords are braked: with `--tunnel` or `--trust-proxy`, per address and per user name ([remote-access.md](remote-access.md#--trust-proxy-keelson_trust_proxy1)); otherwise five wrong passwords lock that user name for a minute.
- One account per person, so access can be removed individually. API keys are for scripts only; never put a key in a URL.

## 1. Run locally

Download the binary for your platform from the repository's GitHub Releases (`keelson-<target>.tar.gz` / `.zip`; a release is built when a `v*` tag is pushed). Binaries are unsigned, so macOS and Windows may warn on first run.

```sh
keelson serve --contract contract.yaml --db keelson.db --port 8080 --public-url https://keelson.example.com
```

Open `http://localhost:8080/` on that machine and create the admin account, then add your staff in **Settings → People**. `--public-url` is the address people and Claude will use; Keelson puts it in its OAuth metadata. Leave it out for local-only use.

- UI: `http://localhost:8080/`
- REST: `http://localhost:8080/api/v1/...`
- MCP (Streamable HTTP, JSON responses, stateless): `POST http://localhost:8080/mcp`
- People sign in with user name and password (browser session cookie). MCP clients sign in through OAuth. Scripts send `Authorization: Bearer <key>` with an API key from Settings.
- With no contract file yet, the UI opens a template gallery (CRM or an empty workspace).
- AI clients are capped at Builder whatever the person's role: approving a change is a human step in the UI.

## 2. Quick test: quick tunnel

```sh
keelson serve --tunnel quick        # or, by hand: cloudflared tunnel --url http://127.0.0.1:8080
```

This prints a random `trycloudflare.com` URL. Run by hand, add `--trust-proxy` to `keelson serve` so client addresses are recorded. Limits, per [Cloudflare: Quick Tunnels](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/trycloudflare/):

- For testing and development only; no uptime guarantee.
- Up to 200 in-flight requests; more return `429`.
- No Server-Sent Events. Keelson's MCP endpoint replies in JSON, so this does not affect it.
- Cloudflare Access cannot be put in front of it (no domain of your own). Use it for minutes, not days, and only after the admin account exists.

## 3. Company use: named tunnel on your own domain

Prerequisite: the domain is added to your Cloudflare account. Steps per [Cloudflare: create a tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/get-started/create-remote-tunnel/):

1. Create the Access application in section 4 **first**. Cloudflare recommends this order, otherwise the app is public the moment the route exists ([Cloudflare: self-hosted app](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/self-hosted-public-app/)).
2. Dashboard: **Networking > Tunnels > Create a tunnel**. Name it, choose your OS, and run the install command shown on the machine that runs Keelson.
3. Open the tunnel, **Routes > Add route > Published application**. Enter the subdomain and domain (e.g. `keelson.example.com`) and Service URL `http://localhost:8080`.
4. Confirm the tunnel shows `Healthy`. `cloudflared` needs outbound port 7844; no inbound firewall rule is needed.

The server is only reachable while your machine, Keelson and `cloudflared` are all running.

## 4. Cloudflare Access: who can reach the UI

Per [Cloudflare: self-hosted app](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/self-hosted-public-app/):

1. **Zero Trust > Access controls > Applications > Create new application > Self-hosted and private > Add public hostname**; choose `keelson.example.com`.
2. Add an Allow policy for your staff (for example, your company email domain) and select the identity provider. Applications are deny by default.
3. Set the session duration and select **Create**.

Staff then sign in through Access before the UI loads, and then sign in to Keelson. Non-browser clients (Claude Code, scripts) cannot complete this browser login, so read section 5 before putting Access on the whole hostname. To keep Access on the whole hostname and still let AI clients in, bypass only the AI-client paths listed in [remote-access.md: A sign-in gate in front](remote-access.md#a-sign-in-gate-in-front-cloudflare-access); Settings > Remote access then shows whether the gate is seen and whether AI clients get past it.

## 5. Connecting Claude

### 5.1 Claude Code (bearer header, connects from your machine)

Per [Claude Code: MCP](https://code.claude.com/docs/en/mcp):

```sh
claude mcp add --transport http keelson https://keelson.example.com/mcp \
  --header "Authorization: Bearer <key>"
```

Or leave the header out: Claude Code then opens Keelson's sign-in page in your browser (OAuth), the same as in 5.3.

For a team-shared `.mcp.json` (`--scope project`), keep the key out of git with env expansion:

```json
{ "mcpServers": { "keelson": { "type": "http", "url": "https://keelson.example.com/mcp",
    "headers": { "Authorization": "Bearer ${KEELSON_KEY}" } } } }
```

Check the connection with `/mcp`. If the hostname is behind Access, a plain bearer call is stopped at Access. Access service tokens (`CF-Access-Client-Id` / `CF-Access-Client-Secret` headers, named in [Cloudflare: MCP server portals](https://developers.cloudflare.com/cloudflare-one/access-controls/ai-controls/mcp-portals/)) are the usual way for non-browser clients; using them from Claude Code together with the Keelson key is **not confirmed** in the docs read.

Local, no network: `claude mcp add --transport stdio keelson -- keelson mcp --contract contract.yaml --db keelson.db`.

### 5.2 Claude Desktop

- **Local (stdio):** Settings > Developer > Edit Config, then add to `claude_desktop_config.json` and restart ([MCP: connect local servers](https://modelcontextprotocol.io/docs/develop/connect-local-servers)). Use absolute paths.

  ```json
  { "mcpServers": { "keelson": { "command": "/path/to/keelson",
      "args": ["mcp", "--contract", "/path/to/contract.yaml", "--db", "/path/to/keelson.db"] } } }
  ```

- **Remote URL:** added as a custom connector, same as claude.ai (5.3). Claude connects "from Anthropic's cloud infrastructure, rather than from your local device", and this applies to Claude Desktop too ([Claude: custom connectors](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)). A remote URL with a bearer header in `claude_desktop_config.json` is **not confirmed**.

### 5.3 claude.ai custom connectors

Claude reaches the server from Anthropic's cloud (egress range `160.79.104.0/21`), so `localhost` and VPN-only addresses do not work; the URL must be public HTTPS on port 443. Supported auth, per [Claude: authentication for connectors](https://claude.com/docs/connectors/building/authentication.md) and [Claude: add a custom connector](https://claude.com/docs/connectors/custom/add-unlisted):

| Method | Status | Fit with Keelson today |
| - | - | - |
| OAuth 2.0 (CIMD, DCR, or your own client ID/secret; PKCE S256; callback `https://claude.ai/api/mcp/auth_callback`) | Supported by default | **Built in** (dynamic client registration + PKCE S256). See "Built-in OAuth" below. Tested with a scripted client, not yet against claude.ai itself. |
| Request headers (fixed API key / bearer token; `authorization` is an allowed name; enter the full value `Bearer <key>`) | **Beta, limited set of organisations.** No **Request headers** section in the dialog means no access. | Works directly with a Keelson key (Option B). |
| No sign-in | Supported by default | Only if Keelson has no keys. Do not use. |

Adding it: Team/Enterprise owner goes to **Organization settings > Connectors > Add > Custom > Web**; Free/Pro/Max go to **Customize > Connectors > Add > Add custom connector**. Auth settings cannot be edited later; remove and re-add to rotate a key.

**Built-in OAuth (recommended): no key in Claude, no extra Cloudflare product.**

1. Start Keelson with `--public-url https://keelson.example.com` and publish that hostname through the tunnel (section 3). Do **not** put a Cloudflare Access browser login on the AI-client paths: an AI client's servers cannot pass it. Either leave Access off this hostname, or gate it and bypass only those paths ([remote-access.md](remote-access.md#paths-ai-clients-need-past-the-gate)). Keelson's own sign-in protects `/mcp` and `/api`.
2. In Claude, add a custom connector with URL `https://keelson.example.com/mcp` and leave the OAuth client fields empty. Claude registers itself (dynamic client registration).
3. Each person presses Connect, lands on Keelson's sign-in page, signs in with **their own Keelson account**, chooses "work with records" or "also propose changes", and presses Allow.
4. Claude receives a one-hour access token and a 30-day rotating refresh token tied to that person. Their password is never given to Claude. Every action is audited under that person's name.
5. To cut someone off: remove them in **Settings → People**. Their browser session and their AI client access stop at once.

Limits: no SSO yet, so these are Keelson accounts, not your company identity provider. OAuth tokens are capped at Builder, so a connected AI client can propose but never approve a change. Endpoints: `/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`, `/oauth/register`, `/oauth/authorize`, `/oauth/token`.

**Option A: Cloudflare MCP server portal (OAuth in front, Keelson key behind).** Use this instead if you want sign-in through your company identity provider rather than Keelson accounts. The portal then needs a Keelson API key (Settings → API keys) as its upstream credential. Per [Cloudflare: MCP server portals](https://developers.cloudflare.com/cloudflare-one/access-controls/ai-controls/mcp-portals/):

1. Needs a domain on Cloudflare and an identity provider in Zero Trust.
2. **Zero Trust > Access controls > MCP Portals > MCP servers**: add Keelson's `https://keelson.example.com/mcp`. The API field `auth_type: bearer` covers "a static bearer token or custom authentication headers"; set the Keelson key there. The dashboard label for this is **not confirmed** (documented in the API section only).
3. **Add server portal** on its own hostname (e.g. `mcp.example.com`), attach the server, add an Access policy for your staff.
4. Portal **Advanced settings > Allowed redirect URIs**: add `https://claude.ai/api/mcp/auth_callback`.
5. In Claude, add a custom connector with `https://mcp.example.com/mcp`. Each user signs in through Access in a browser on first connect.

Points to know: all portal users share the one Keelson key (assumed, not stated); tool calls time out after 60 seconds; and Cloudflare warns that blocked users "can still connect to the server ... by using its direct URL". So the direct Keelson hostname is protected only by the Keelson key unless you also restrict it. Cloudflare documents a private-network route for portals (tunnel private hostname with Gateway routing); whether a portal can reach an upstream sitting behind a self-hosted Access app is **not confirmed**. Plan and pricing for portals: **not confirmed**.

**Option B: request headers, no OAuth.** If your Claude organisation has the beta, add `https://keelson.example.com/mcp` with **No sign-in** and a request header `authorization` = `Bearer <key>`. The whole organisation shares that key. The `/mcp` path cannot sit behind an Access browser login in this setup. Sending Access service-token headers from Claude needs custom header names, which Anthropic must approve: **not confirmed**.

**Not a fit today: Access Managed OAuth directly on the Keelson hostname.** [Cloudflare: Managed OAuth](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/managed-oauth/) makes Access the OAuth server for a self-hosted app (dynamic client registration supported), but the client then sends an opaque Access token and the origin is expected to trust the `Cf-Access-Jwt-Assertion` header. Cloudflare says to enable it only for MCP servers that validate the Access JWT. Keelson expects its own key in `Authorization` and does not validate Access JWTs; what reaches the origin in `Authorization` is **not confirmed**.

**Also not a fit for most:** Anthropic's own [MCP tunnels](https://claude.com/docs/connectors/mcp-tunnels/overview) are a research preview, Enterprise plan by request, and expect OAuth on the MCP server.

## 6. Checklist before sharing the URL

- [ ] The admin account exists (created on the server machine) and uses a strong password.
- [ ] A request to `/mcp` without credentials returns 401.
- [ ] `--public-url` matches the tunnel hostname exactly.
- [ ] One account per person; roles set in Settings → People.
- [ ] Everyone given an account is cleared to see all data in this Keelson instance.
