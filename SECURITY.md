# Security

## Reporting a vulnerability

Report security problems privately, not in a public issue. Use GitHub's
**Report a vulnerability** button on the repository's Security tab (private
vulnerability reporting). If that is unavailable, contact the maintainer at the address
on the project's commits. You should hear back within a week.

In scope: the bot, the HTTP API and web app, the MCP transport, the admin interface, the
ingest tooling,
and the deployment files in this repository. Out of scope: the third-party services the
bot talks to (Discord, Scryfall, model providers, Cloudflare).

## Deployment assumptions

Operators should know these properties. The reasoning behind each is in
`docs/DEPLOYMENT.md` and the comments in `.env.example`.

- **Spend is the main asset to protect.** Every model call, embeddings included, goes
  through a hard cap (`JUDGE_MAX_USD`) that reserves the worst case before sending. The anonymous API
  adds a per-IP fixed-window rate limit ahead of the concurrency semaphore. Behind a
  Cloudflare Tunnel the runbook puts a Cloudflare rate-limiting rule in front of that;
  behind the bundled HTTPS site or the operator's own proxy, the process's limit, the
  semaphore and the cap are what there is.
- **Rate limiting buckets on an address the caller cannot choose.** `API_CLIENT_IP`
  is `peer`, `proxy` (`X-Judgebot-Client-IP`) or `cloudflare` (`CF-Connecting-IP`).
  `X-Forwarded-For` is never read, because Cloudflare appends to a caller-supplied
  header instead of replacing it, which would give every request a fresh allowance.
  `cloudflare` is only sound when nothing but Cloudflare can reach the origin. `proxy`
  is only sound while the bundled `edge` site, which overwrites the header, or the
  operator's own proxy is the only public route: the compose proxy's tunnel and admin
  sites remove a caller's copy, and judgebot reads it only as a single copy from a
  loopback or private peer. The peer check stops only a caller connecting from a
  public address of its own: where Docker rewrites the source (its userland proxy for
  IPv6, rootless Docker, Docker Desktop) every caller is private. The proxy's `:8788`
  site, which the host's `127.0.0.1:8787` maps to, passes the client headers through
  and is reachable from every container on the compose network: a tunnel or proxy
  pointed at `proxy:8788` or `judgebot:8787`, or a non-loopback host address mapped to
  8788, would pass a forged one. A compose override that publishes 8787 on a LAN
  address lets that network choose `CF-Connecting-IP` under `cloudflare`. An IPv6
  address is counted by its /64.
- **The MCP endpoint is bearer-token only and off by default.** It mounts only when
  `judgebot` is launched with `--mcp` *and* `MCP_TOKEN` (at least 24 bytes) is set.
  The flag alone is refused at startup, and the token alone serves nothing. The token is
  compared in constant time. Its own `judge` quota (`MCP_JUDGE_LIMIT`) bounds what a
  leaked token can spend. `MCP_ALLOWED_HOSTS` must name the public hostname. To rotate
  the token, change the variable and deploy (`scripts/deploy.sh`), which replaces `judgebot`.
- **The operator's reads have their own credentials and their own listener.** Private
  calls, askers' Discord ids, raters and failed questions are readable only by the
  operator (D37):
  - The admin pages (`--admin`) listen on `ADMIN_ADDR` (loopback; in compose,
    `127.0.0.1:${ADMIN_PORT:-8789}` on the host through the proxy) behind `ADMIN_TOKEN`. The public
    listener answers their paths 404, and neither the public site nor the tunnel points
    at them. cloudflared
    shares the compose network and could reach the port, so the token is the guard
    there.
  - `/mcp` offers the admin tools only to `MCP_ADMIN_TOKEN` (off unless set). `MCP_TOKEN`
    reaches a handler whose type has no admin tools. Which handler a request reaches is
    one constant-time comparison of its bearer token against each, covered by a test.
  - Each token is at least 24 bytes and compared in constant time, and no two of
    `MCP_TOKEN`, `MCP_ADMIN_TOKEN` and `ADMIN_TOKEN` may be equal.
  - Stdio `judge-mcp` and `judge-cli` hold the admin reads too: whoever runs them already
    holds `DATABASE_URL`. So does any program built on `judge_agent::Toolbox::from_env`,
    which connects with it.
- **Public calls are published.** Under `--web`, unless `JUDGE_FEED=false`, the feed
  (`/feed`, `GET /api/feed`, `GET /api/calls/{id}`) and the dashboard (`GET /api/stats`)
  show every call not asked private, within `JUDGE_FEED_DAYS` when set, with the Discord
  asker's username, and never the asker's id, the server or the channel. Raters' comments
  (without who wrote them), the cost and the models are added only by
  `JUDGE_PUBLIC_FEEDBACK`, `JUDGE_PUBLIC_COST` and `JUDGE_PUBLIC_MODELS`, all off by
  default. A comment is published only once it is tagged, and never one tagged spam,
  harassment or junk or one whose queue item the operator dismissed.
- **A rater's comment is read by a model.** Unless `JUDGE_FEEDBACK_TAGGING=false`, each
  comment is sent to the tagging model's provider with the question and answer it
  is about, a private call's included, to be filed under tags for the operator (D50).
  The comment is treated as untrusted text: it is quoted in the request, the reply can
  only be tags from a fixed list, and a tag never changes a rating's score or what a
  later question is answered from. The model that answers questions never reads a
  comment.
- **Secrets never live in tracked files.** `judge.toml` names environment variables.
  `.env` holds the keys `judgebot` reads. `.env.deploy` holds the tunnel and backup
  credentials that only `cloudflared`, the `backup` service and the backup script read;
  the `backup` service reads nothing of `.env`. Every credential type
  in the code redacts itself in `Debug`.
- **Any credential can be a file instead** (`NAME_FILE`, D47), mounted with Compose's
  `secrets:`, so `docker inspect` and `docker compose config` show a path rather than
  the value (`docs/DEPLOYMENT.md` §4, Secret files). The files are as readable on the
  host as `.env` is.
- **Postgres, the API and the admin interface bind to loopback** in `docker-compose.yml`. The compose
  database uses a default password (`judgebot`), which is fine only while that binding
  holds. Change it if you publish the port. The `public` profile's `edge` service is the
  one thing that publishes on every address (ports 80 and 443), and it forwards to the
  API's port alone.
- **The image runs as `nobody`** and is rebuilt by CI from the committed lockfiles.
- **User data stored:**
  - the question and answer text of every call, private ones included
  - the Discord thread or web session id it was asked in, and the interface
  - for a Discord question, the asker's user id and username at asking time
  - the Discord user id of anyone who presses a rating button, the score (*Correct* or
    *Incorrect*), and the comment they write with it, if any (up to 2000 characters),
    with the tags it is filed under. The operator reads comments in the feedback queue
    (`feedback_queue`, with the operator's note on it)
  - for a rating given on the web: the browser tab's session id (the one its questions
    share history under), the comment, the name the rater signed it with, and the address
    and user agent it came from. Address and user agent are cleared once the rating is
    `FEEDBACK_IP_DAYS` old (default 90, at most 3650, never kept for good) by every
    rating written and by each refresh's `sweep` step; the rating and its comment stay.
  - a comment tagged nothing but spam, harassment or junk is deleted by the refresh as
    the operator set (`JUDGE_FEEDBACK_DELETE`, by default all three, 30 days after
    tagging), with or without its rating (`JUDGE_FEEDBACK_DELETE_RATINGS`, by default
    without)
  - for a call that failed (`failed_calls`): the question, the error, the model's answer
    text and, for a Discord question, the asker's user id and username. Pruned to 30
    days / 500 rows when a later failure is recorded.
  - for each run of the pipeline (`judge_runs`): the interface, whether it was private,
    how it ended, when, and the models, tokens and cost of each request. No text and no
    user id.
  - for each "did you mean?" prompt a card is picked from (`pick_claims`): the Discord
    message id, when the prompt was shown and a short digest of its content. No text and
    no user id; rows are deleted after a day.

  Calls are kept until the operator's `JUDGE_CALL_RETENTION_DAYS` (unset: kept), then
  deleted with their ratings by the next refresh.

  `/forget` deletes the user's ratings with their comments and feedback-queue items (the
  operator's notes on them included), and removes their id and username from their
  calls and failed calls, and their id from the record of when their comments were sent
  for tagging (`tag_sends`: a user id and a time, kept about an hour). A private call loses its question, answer, citations and card ids too,
  and a failed one its text. A public call keeps its text, which the channel saw.

  To answer messages (questions by mention, and Discord replies where replies are on)
  the bot asks for the server's messages, which is not a privileged intent. With
  `DISCORD_MENTIONS=false` it requests no gateway intents and receives only its own
  commands, buttons and forms. Otherwise Discord sends it every message of the channels
  it can see, with the text of those that mention it (of all of them with
  `DISCORD_MESSAGE_CONTENT=true`). It reads a message only when it names the bot or is a
  reply to one of its own answers, and stores one only when it answers it, as a question. Process logs at `info` record each rating with the user id and whether
  it has a comment, and each tagging with the call, the user id and the tags, never the
  comment's text. A tagging whose reply does not parse logs that reply at `warn`, cut
  to 200 characters on one line, and a model may have repeated part of the comment in it. The compose file rotates them at 30 MB per
  container. Shipping or dropping them is up to the operator.
