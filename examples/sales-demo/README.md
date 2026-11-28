# Keelson sales demo (Next.js)

The live demo at https://demo.keelson.ossmalaysia.com: a Next.js front-end
written by Claude Code on a Keelson backend.

- **People sign in on Keelson** (OAuth 2.1 with PKCE, the same way AI clients
  connect). The app never sees a password; it calls Keelson with a token that
  acts as the person, so Keelson applies their role.
- **The front-end holds no business rules.** Stages, allowed moves, the
  lost-reason rule, the weighted forecast and who sees which deals and fields
  all come from Keelson. When Keelson refuses something, the card shows its
  message.

Two demo accounts show the roles: `sales.demo` sees only the deals they own,
with cost and margin hidden; `manager.demo` sees every deal and the margin.

## Run it locally

Start Keelson with the CRM template and register this app as a client:

```bash
keelson dev --template crm
```

```bash
curl -s -X POST http://localhost:8080/oauth/register -H "Content-Type: application/json" \
  -d '{"client_name":"Sales demo","redirect_uris":["http://localhost:3000/auth/callback"]}'
```

Copy `.env.example` to `.env.local`, set `KEELSON_CLIENT_ID` to the returned
`client_id`, then:

```bash
npm install
npm run dev
```

Open http://localhost:3000 and sign in with a Keelson account.

## How sign-in works

| File | Does |
|---|---|
| `app/auth/login/route.ts` | Makes a PKCE verifier and state, sends the visitor to Keelson's `/oauth/authorize` |
| `app/auth/callback/route.ts` | Checks the state and trades the code for tokens at `/oauth/token` |
| `app/auth/refresh/route.ts` | Swaps the refresh token for a new access token |
| `app/auth/logout/route.ts`, `app/auth/expired/route.ts` | Forget the tokens |
| `lib/session.ts` | Reads the token from httpOnly cookies; sends visitors who are not signed in to `/signin` |
| `lib/keelson.ts` | Calls Keelson's REST API as the signed-in person |

## Deploy to Cloudflare

Built with the OpenNext adapter for Cloudflare Workers. `wrangler.jsonc` sets
`KEELSON_URL`, `KEELSON_CLIENT_ID` and the custom domain; register the
production callback URL on the production Keelson first.

```bash
npm run deploy
```
