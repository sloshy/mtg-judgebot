# web

The web front end: one SolidJS 2 page, built with Vite, in two parts.

- **The public page** is served by `judgebot --web` from `WEB_DIST`. The Docker image
  builds it into `/srv/web`, and the compose file passes `--api --web`. Without the flag
  it is not served. It asks questions (`src/App.tsx`, `POST /api/judge`) and shows the
  public feed (`src/Feed.tsx`: `/feed`, `/calls/<id>`, `/users/<name>`) and the dashboard
  (`src/Dashboard.tsx`). There are no accounts. An answer can be rated and replied to
  here where the instance allows it (`src/Rating.tsx`, `src/Replying.tsx`).
- **The admin pages** (`src/admin/`) are served under `/admin` by `judgebot --admin`, on a
  listener of their own, behind a token.

`src/router.ts` routes both by the address. Every string is in `src/messages.ts` and
`src/admin/messages.ts`. Mana and card symbols are Scryfall's SVGs (`src/Symbols.tsx`).
The header's documentation link is `VITE_DOCS_URL` at build time, else the project's site
(`src/links.ts`).

```sh
npm ci
npm run dev      # Vite on :5173, proxying /api to a local `cargo run -p judgebot -- --api --web` on :8787
npm run build    # tsc + vite build → dist/
npm run e2e      # the browser suite (e2e/, Playwright) on its own dev server, :5183;
                 # once before it: npx playwright install chromium
```

`CONVENTIONS.md` is how the page is written (it is Solid 2). `npm run lint` runs Biome
and oxlint with the Solid 2 rules.

The browser suite answers every `/api` and `/admin/api` call itself
(`e2e/helpers/test.ts`), so it needs no `judgebot`. `npm run e2e -- e2e/feed.spec.ts`
runs one file. `scripts/check.sh e2e` is the same run as CI's.

The page keeps a random client id in `sessionStorage`. Follow-up questions in one
browser tab share a history (`web:<uuid>` thread ids on the server), and closing the tab
ends it. The admin pages keep their token there too. `localStorage` keeps three display
choices: the theme, the feed's layout and whether the web's ratings are counted.
