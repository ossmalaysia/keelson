# keelson.ossmalaysia.com

The Keelson landing page: static files in `public/`, served by the Cloudflare
Worker `keelson-site` on the `ossmalaysia.com` zone. `src/worker.js` adds the
contact form's Web3Forms access key to the page as it is served; the key is the
Worker secret `WEB3FORMS_ACCESS_KEY` and is not in this repository.

## Deploying

The Worker is connected to this repository (Cloudflare Workers Builds): every
push to `main` that changes something under `site/` deploys it. Nothing to run
by hand.

To deploy from a machine instead, from this folder:

```bash
npx wrangler deploy
```

(`npx wrangler login` first, with an account that can manage `ossmalaysia.com`.)

To change the form's key: `npx wrangler secret put WEB3FORMS_ACCESS_KEY`, and
type the key at the prompt.
