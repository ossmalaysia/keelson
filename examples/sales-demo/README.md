# Keelson sales demo (Next.js)

The live demo at https://demo.keelson.ossmalaysia.com: a Next.js front-end
written by Claude Code on a Keelson backend. The pipeline board, the allowed
moves, the lost-reason rule and the weighted forecast all come from Keelson's
contract; the front-end holds no business rules and shows Keelson's message when
it refuses something.

## Run it locally

```bash
keelson dev --template crm
```

```bash
npm install
npm run dev
```

Open http://localhost:3000. Against a real server, copy `.env.example` to
`.env.local` and set `KEELSON_URL` and an API key from Keelson Settings → API keys.

## Deploy to Cloudflare

Built with the OpenNext adapter for Cloudflare Workers:

```bash
npx wrangler secret put KEELSON_API_KEY
npm run deploy
```

`wrangler.jsonc` sets `KEELSON_URL` and the custom domain.
