# keelson.ossmalaysia.com

The Keelson landing page: one HTML file and an icon, served by a Cloudflare
Worker with static assets on the `ossmalaysia.com` zone.

To update it, edit `index.html`, then from this folder:

```bash
npx wrangler deploy
```

(`npx wrangler login` first, with an account that can manage `ossmalaysia.com`.)