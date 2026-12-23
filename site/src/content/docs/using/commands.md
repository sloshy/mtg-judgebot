---
title: Command reference
description: The judgebot roles, every subcommand of judgebot ingest and judgebot backup, judge-eval and judge-cli, and the compose and script entry points.
sidebar:
  order: 5
---

Each binary prints its usage with `--help`. Every binary reads `.env` from the working
directory, and `judgebot backup` reads `.env.deploy` before it. A missing file is fine,
and a malformed one is an error. The containers get theirs through compose.

## `judgebot`

The one long-running binary. What a process does is a set of roles, at least one, named
as flags: `cargo run --release -p judgebot -- --api --web`. With no flags it reads
`JUDGE_ROLES`, the same flags separated by spaces. Every role's requirements are checked
before anything connects or binds, and every unmet one is reported at once. The serving
roles also need a chat model that builds (`ANTHROPIC_API_KEY` or a `judge.toml`). The
HTTP listener is bound before the Discord gateway is contacted. Of the processes running
`--discord` on one database, only the one holding the gateway lease connects; the others
stand by and take over when it goes.

| Role | What it runs | Requires |
| --- | --- | --- |
| `--discord` | The Discord bot | `DISCORD_TOKEN`, `JUDGE_OPERATOR_DISCORD` |
| `--api` | `POST /api/judge`, the anonymous question route | `JUDGE_OPERATOR_EMAIL` |
| `--web` | The built web app, from `WEB_DIST` | `JUDGE_OPERATOR_EMAIL`, a built `index.html` |
| `--mcp` | The MCP transport at `/mcp` | `JUDGE_OPERATOR_EMAIL`, `MCP_TOKEN` |
| `--admin` | The operator's pages and reads on `ADMIN_ADDR` (default `127.0.0.1:8789`) | `ADMIN_TOKEN` (its own), a built `index.html` |
| `--jobs` | The scheduled data refresh, every `JUDGE_REFRESH_HOURS` (`0` turns it off) | a schedule that is on, when it is the only role |

The network roles (`--api`, `--web`, `--mcp`) share one listener on `API_ADDR`, which
also serves `GET /api/health` and `GET /api/about`. `--admin` listens on a port of its
own and needs no model. The roles of one process share one
spend meter, so `JUDGE_MAX_USD` caps them together. `--jobs` against a development
database refreshes it for real: leave it off there, or set `JUDGE_REFRESH_HOURS=0`.

When two serving roles run together, the first to stop ends the process with a non-zero
status, so the restart policy brings it back whole. The refresh runs on a thread of its
own. If that thread ends beside serving roles, it is logged as an error and the process
keeps answering. In a process whose only role is `--jobs`, the process exits non-zero.

The compose service `judgebot` runs `JUDGE_ROLES` when it is set in `.env`, else every
role but `--mcp` and `--admin` (`--discord --api --web --jobs`). A process started with
`API_INTERFACES` set, the variable the 1.x `api` service read, refuses to start and names
the `JUDGE_ROLES` line that replaces it.

## `judgebot ingest`

Run `cargo run --release -p judgebot -- ingest <command>`. In the image, run
`docker compose run --rm refresh <command>` for the commands that need no file from the
repository. The image has the binaries and the cache volume, not `data/`. Mount a file
with `-v ./data:/data:ro` for `aliases`, `notes` and `rules <path>`.

Every command that writes data takes the refresh lease first, a database lock, and waits
up to an hour for a command that holds it, so two never overlap. `migrate` (its own lock) and `emoji`
(no database) do not.

| Command | What it does |
| --- | --- |
| `init` | The whole first load: `migrate`, `cards`, `rules latest`, `aliases`, `notes`, `retire`, `embed`, `emoji`, each logged with its time. It is recorded as a manual refresh run, so the schedule counts the load as a refresh. Stops at the first failure. Every step is idempotent, so run it again. `embed` skips itself with no embedder and `emoji` with no `DISCORD_TOKEN`. On a database holding no vectors it takes the configured embedder's width, as `reembed --yes` would. It loads the built-in alias and note lists with your changes over them. |
| `migrate` | Apply pending schema migrations. `judgebot` does this at startup unless `JUDGE_AUTO_MIGRATE=false`. |
| `cards` | Scryfall bulk sync: cards, faces, printed names, rulings. Cached in `INGEST_CACHE_DIR`. |
| `rules <url\|path>` | Parse a Comprehensive Rules text file into rule-level and leaf rows. Rules whose text changed lose their embedding. |
| `rules latest` | The CR linked from Wizards' rules page, only if its date differs from the stored `cr_version`. |
| `aliases [yaml]` | Load the nickname → card list: the copy of `data/aliases.yaml` built into the binary, with your changes over it. A file replaces your changes: `name: Card Name` adds or repoints a nickname, `name: null` turns a built-in one off. |
| `aliases --changes` | Print your changes as such a file. Loads nothing. |
| `aliases --clear` | Drop your changes and load the built-in list as it is. |
| `notes [yaml]` | The same for the hand-written notes on "nightmare" cards (`data/notes.yaml`), with the same flags. A file maps a card name to its note. |
| `embed` | Embed rows with no vector, with the configured embedder. Refuses if the database holds another embedding space or the columns' width differs. |
| `reembed [--yes] [--clear]` | Make the database hold the configured embedder's space: retype the columns, clear every vector, record the space, then embed all. Without `--yes` it prints the row counts and a rough cost and changes nothing. When the database is already in the right space, it only fills empty rows. `--clear` re-pays every row. |
| `emoji` | Upload Scryfall's card symbols as the bot's application emoji. Needs only `DISCORD_TOKEN`. |
| `retire` | Retire calls whose citations no longer hold against current rules, rulings, Oracle text and format legality. Restore those that hold again. |
| `prune` | Delete calls older than `JUDGE_CALL_RETENTION_DAYS`, with their ratings. Their usage records in `judge_runs` stay. Does nothing when the variable is unset or `0`. |
| `upgrade` | Print what this binary's pending migrations are, changing nothing: `upgrade: in-place` (they run beside the release now running), `upgrade: major` (they wait for it to stop, with a maintenance reply meanwhile) or `upgrade: major-from-1.x`, after an `auto-migrate: off` line when `JUDGE_AUTO_MIGRATE=false`. `scripts/deploy.sh` asks the new image this before it deploys, and refuses a major with migrations off. |
| `refresh` | `cards`, `rules latest`, `lists` (reload a built-in alias or note list an upgrade changed), `prune`, `sweep` (clear web ratings' addresses past `FEEDBACK_IP_DAYS`, and delete the comments `JUDGE_FEEDBACK_DELETE` names once they are `JUDGE_FEEDBACK_DELETE_DAYS` old), `retire`, `embed`, `emoji`. Every step runs even if one fails, and the exit code is ≠ 0 if any did. `prune` with no retention, `embed` with no embedder and `emoji` with no `DISCORD_TOKEN` are skipped, not failed. Each run is recorded in `refresh_runs`. `judgebot --jobs` runs the same steps every `JUDGE_REFRESH_HOURS`, taking turns with this command through the lease. |

## `judgebot backup`

The database backup to an S3-compatible store (Cloudflare R2, AWS S3, Backblaze B2,
MinIO). In the image, run `docker compose run --rm backup <command>`. The settings are
`.env.deploy`'s (`BACKUP_S3_*`, `BACKUP_*`, `JUDGE_ALERT_WEBHOOK`), plus `DATABASE_URL`
for `run` and `serve`; the [configuration reference](../../self-hosting/configuration/)
lists them. A missing or malformed one is an error naming each, and a pre-2.0.0 `R2_*`
one names the line that replaces it; `run` and `serve` post the names to
`JUDGE_ALERT_WEBHOOK`, and `serve` then stays up refusing until stopped. Logs go to
standard error.

| Command | What it does |
| --- | --- |
| `run` | Dump the database (`pg_dump -Fc`, gzipped), refuse a dump under `BACKUP_MIN_BYTES`, upload it as `judgebot-<UTC stamp>.dump.gz`, then prune backups older than `BACKUP_KEEP_DAYS` (never the two newest) and copy it to `BACKUP_KEEP_LOCAL` when set. Exits non-zero and posts to `JUDGE_ALERT_WEBHOOK` on a failure. |
| `list` | The objects under `BACKUP_PREFIX`, oldest first. |
| `fetch <name> [file]` | Download one to `file`, or to standard output, which must not be a terminal (`docker compose run --rm --no-deps -T backup fetch <name> > <name>`). |
| `serve` | The `backup` compose service: a backup whenever the newest in the bucket is `BACKUP_EVERY_DAYS` old, checked hourly. Retries a failure after an hour, then less often, and posts the first failure of a streak, a failure at a different step, and the recovery. |
| `check` | Read the settings and find `pg_dump` as `run` would, sending nothing; exits non-zero naming each problem. `scripts/deploy.sh` runs it with the new image before a deploy when the `backup` profile is on. |

`scripts/backup-db.sh` writes the same objects, so each reads the other's backups.

## `judge-eval`

`cargo run -p judge-eval -- <command>`.

`EVAL_DATABASE` names another database on the same server to run against, leaving the
rest of `DATABASE_URL` as it is. Stored calls are shown to the model as examples, so
compare models on a copy that holds none.

| Command | What it does |
| --- | --- |
| `recall [--vectors]` | The retrieval gate: are the gold set's expected rules in the retrieved context? Free. `--vectors` adds the vector search (~$0.001). Exit ≠ 0 below 90% retrieved or 75% shown within the synthesis budget. |
| `answer --label L [--limit N] [--ids a,b] [--max-usd X] [--out path] [--gold path] [--gold-extraction] [--grade] [--config judge.toml] [--concurrency N]` | A live run of the full pipeline over the gold set, scored and stored under `eval/runs/`. About $2.15 for all 29 questions. `--grade` grades the answers afterwards, as `grade` does, on the same spend cap. `--concurrency` answers N questions at once after the first (default 1); each question's time then includes waiting on the others. Each run ends the material it sends with a line naming the run, so no run is billed for another's prompt cache of the same question; each row records its tokens and whether its material was written cold, as a production question's is. |
| `grade <run.json> [--max-usd X] [--config judge.toml] [--gold path] [--force] [--concurrency N]` | The configured synthesis model grades each stored answer: whether its ruling follows from its quotes, whether it agrees with the reference, and which remarks are wrong. Written into the run file. About $0.02 an answer, capped at `--max-usd` (default $1.00). Run it again to resume. `--force` grades every answer again. Exit ≠ 0 when a grade failed or the pass stopped. |
| `rescore <run.json>` | Re-score a stored run after a gold-set edit. Free. |
| `sweep <plan.toml> [--dry-run] [--summary] [--only extract,synth,pipeline] [--repeats N] [--max-usd X] [--concurrency N] [--parallel N]` | A models × efforts grid from a plan file (`eval/sweeps/`): the extraction stage alone (source, cards, category and the rules the synthesis would be shown), the synthesis stage on the gold extraction, and named end-to-end configurations, each run `repeats` times and graded by one fixed model. Writes every run, a `judge.toml` per cell and `summary.md` (the mean of each cell, with the range across repeats) under `eval/runs/sweep-<label>/`. Resumable: a finished run is not repeated, and `max_usd` caps the sweep across invocations through its `ledger.jsonl`. `concurrency` (default 4) questions run at once within a run and `parallel_runs` (default 3) runs at once, spread across models; each run holds its cap from the sweep's while it runs, so the runs in flight never pass `max_usd`. `--dry-run` lists the runs and what is done, spending nothing. |
| `show <run.json>` | Bot and gold answers side by side, with each answer's grade. |

## `judge-cli`

`cargo build --release -p judge-agent`, then `target/release/judge-cli <command>`.
JSON goes to stdout and logs to stderr. The admin reads (`stats`, `failures`, `calls`,
`call`) return private material: `judge-cli` holds them because whoever runs it holds
`DATABASE_URL` (D37).

| Command | What it does |
| --- | --- |
| `judge <question> [--thread T] [--pin span=Name]... [--reply-to CALL] [--private]` | The built-in pipeline. Spends model budget. `--reply-to` asks the question as a [reply](../agents/#replies) to a stored call. `--private` stores the call private. |
| `begin <question> [--thread T] [--reply-to CALL] [--private]` | Open a session. Returns the extraction prompt. `--reply-to` makes it a reply to a stored call. `--private` stores its call private. |
| `prompt <session>` / `status <session>` | The current prompt / the session's stage. |
| `extract <session> <file\|->` | Submit the extraction. Returns the synthesis prompt. |
| `rules <session> <id>...` | The one `lookup_rules` round. |
| `verdict <session> <file\|-> [--persist]` | Submit the verdict. It is validated, or rejected with a notice. |
| `persist <session>` | Persist an admitted verdict (idempotent). |
| `card <name>` / `card-info <uuid>` | Resolve a name / a card by id. |
| `get-rules <id>...` / `search <query> [--limit N]` / `glossary <term>` | Rules text, full-text search, glossary. |
| `failures [--limit N]` | `{"failures": [...]}`: the newest failed calls (default 10, at most 100), newest first, each with its `id`: when, thread, interface, the Discord asker's username, whether it was asked privately, the question, the error, why the first attempt was rejected and the answer text of each attempt. Read from `failed_calls`. An admin read. |
| `stats [--days N \| --from D] [--to D] [--interface I] [--asker A] [--model M]` | The admin dashboard, the report the admin page shows, over a range of UTC days: N ending on `--to` (default today; N defaults to 30), or `--from` to `--to`, at most 366. `--asker` takes a Discord username or user id, `--model` a model a run billed; each narrows the calls and runs. Every call counted, private ones included: `questions`, `by_day` per interface (Discord, web, MCP, CLI, agent session, and `agent` for an MCP or CLI call from before 2.0.0) with `private`, `outcomes` grouped, `ratings` (Discord's and the web's apart), the most-asked `categories`, `cards` and `top_askers`, `cost` and `models`. Then `failed_calls`, the spend from the `spend_days` ledger every serving process and `judgebot ingest` keep (`usd`, `spend_by_day`, `spend_by_month`; not narrowed by a filter), the `budget` (the period and cap the instance's serving processes recorded, not this command's own, and what is left; `null` until one has), `run_stats` (runs, cost, outcomes by id, refusals at the cap, cost by model, interface and stage, cost per answer, latency, the dearest runs; `null` with `--asker`, since runs record no asker), retired calls, the ten worst-rated calls, the feedback queue's items per tag by status (`feedback`), and the last five data refresh runs (started, trigger, process, outcome `ok`/`failed`/`stopped`/`running`/`abandoned`, CR version before and after, failed steps; on a schema without the run table, none and a `refresh_runs_note`). An admin read. |
| `calls [--interface I] [--asker A] [--model M] [--private \| --public] [--search Q] [--cursor C]` | Every stored call, private ones included, newest first, 50 a page (`next` is the next page's `--cursor`). `--asker` takes a Discord username or user id, `--model` a model a run billed (the page lists them under `models`), `--search` text in the question, answer or asker's username. Each row has the asker, whether it is private, its run's models and cost. An admin read. |
| `call <id>` | One stored call whole: who asked and where, the question and answer, citations, every rating with its rater, comment and tags, and the run that answered it with each billed request. An admin read. |
| `queue [--status S] [--tag T] [--unwanted] [--interface I] [--rater R] [--cursor C]` | The feedback queue: every rating given a comment, newest first, 50 a page. `--status` is `open`, `resolved` or `dismissed`; `--tag` one of `correction`, `additional_context`, `bad_citation`, `wrong_card`, `misread_question`, `wrong_refusal`, `outdated`, `spam`, `harassment`, `junk`, `other`; `--rater` `discord` or `web`. Items tagged nothing but `spam`, `harassment` or `junk` are left out unless `--unwanted` is given or `--tag` names one of them. An admin read. |
| `queue-show <item>` | One feedback item with its call whole. An admin read. |
| `queue-resolve <item> --note N [--fixed-by F]` | Close an item as fixed: the note (required, up to 2000 characters) says what was done, `--fixed-by` (up to 200) what fixed it. A rater who replaces their comment reopens it. |
| `queue-dismiss <item> --note N` | Close an item with nothing to fix, and why. A dismissed comment is never shown on the public pages (`JUDGE_PUBLIC_FEEDBACK`). |
| `queue-tag <item> <tag>.. [--seen T]` | File the item's comment under these tags, as the operator's, in place of the ones it has. `--seen` takes the item's `commented_at`: the tags are then written only if the comment is still that one. Prints the item. An item with no comment, or a comment replaced since `--seen`, is refused. |
| `admin-url` | The admin page's address with `ADMIN_TOKEN` in its `#token=` fragment, from `ADMIN_ADDR` (an unspecified host prints as `127.0.0.1`). Needs no database. |
| `config` | The resolved provider setup, secrets redacted. |
| `about` | The source offer: the repository holding this instance's source, the commit it was built from, the licence and copyright, and the data's `freshness` (the Comprehensive Rules release loaded and the last refresh). Without a database `freshness` is `null` and the rest still prints. |

## Compose and scripts

| Entry point | What it does |
| --- | --- |
| `scripts/deploy.sh [--pull \| --build]` | The one way to start the stack and to apply any change: a new release, an edited `.env`, `judge.toml` or `docker-compose.yml`, `.env.deploy`, or a profile added to `COMPOSE_PROFILES`. It pulls the image (or builds it from the checkout), starts a new `judgebot` container beside the running one, waits until it is healthy, then stops the old one, which finishes its answers first. A new container that is not healthy is removed and the old one keeps serving. On a first start it starts `db` first, then every service: `judgebot`, `proxy` (which publishes `127.0.0.1:8787`), `edge` (HTTPS on ports 80 and 443 for `JUDGE_DOMAIN`) with `public` in `COMPOSE_PROFILES`, `cloudflared` with `tunnel` and `backup` with `backup`; a later deploy starts a newly enabled one. A major release (`judgebot ingest upgrade` says) takes a backup first when one is configured, and the new container answers with a maintenance reply until the old one has stopped and it has migrated. With the `backup` profile on, it checks the backup's settings with the new image first and recreates the `backup` service at the end; a pre-2.0.0 `R2_*` in `.env.deploy` refuses the deploy. The tunnel's `cloudflared` is replaced the way `judgebot` is, a new one beside the old. It removes the `bot` and `api` containers of a compose file from before `judgebot`, which would otherwise keep running. It refuses while `db`, `proxy` or `edge` differs from what `docker-compose.yml` and `.env` describe, naming the flag that applies it. |
| `scripts/deploy.sh --db` | Start the database alone when it is not running (a first start, before `init`), or update it to the image `docker-compose.yml` pins (a Postgres minor or a pgvector release): pull it, refuse another Postgres major or an older pgvector than the database's extension, take a backup when one is configured, recreate the `db` container (a few seconds' outage), wait until it is healthy, then update the extensions through the running `judgebot`. The only command that recreates the database: `scripts/deploy.sh` without it refuses while the `db` container differs from the service `docker-compose.yml` and `.env` describe (its image, a port such as `DB_PORT`, any setting). |
| `scripts/deploy.sh --proxy` | Replace the `proxy` and `edge` (Caddy) containers with the ones `docker-compose.yml` and `.env` describe, as after a new Caddy release or an edited `proxy` or `edge` service. Only one container can hold their host ports, so new connections wait while one is replaced (up to about 70 s, while the old one finishes its requests). `scripts/deploy.sh` without it refuses while either differs. A Caddyfile edit needs neither: Caddy reloads it in place. |
| `scripts/deploy.sh --db --proxy --pull` | A full redeploy (`scripts/deploy.sh --full` is the same command, `--full --build` the build variant): `--db`, then `--proxy`, then the deploy (`--build` in place of `--pull` builds the image from the checkout). Each step waits for the one before it, in that order whatever order the flags are given in, and the first that fails stops the rest. `--db` and `--proxy` replace nothing when their containers already match `docker-compose.yml`, so the command can be run after any update (`--db` still updates the extensions through the running `judgebot`, which must be up). Leave out a flag to skip its step. |
| `docker compose logs judgebot` | The process's log: the roles it runs, then each role's lines. |
| `docker compose run --rm --entrypoint judge-cli judgebot <command>` | `judge-cli` from the image. |
| `scripts/refresh-data.sh` | A refresh now, or from your own cron with `JUDGE_REFRESH_HOURS=0`: `docker compose run --rm refresh`. Arguments pass through to `judgebot ingest`. It refuses when `db` is not running (`scripts/deploy.sh` starts it). A failed run posts to `JUDGE_ALERT_WEBHOOK` when that is set. |
| `docker compose run --rm backup run\|list` | The `backup` service's commands by hand: a backup now, or the objects in the bucket. `docker compose logs backup` shows the scheduled ones. |
| `docker compose run --rm --no-deps -T backup fetch <name> > <name>` | Download one backup for the restore drill. `-T` keeps the bytes off a terminal. |
| `scripts/backup-db.sh [list\|fetch]` | The same backup from a host cron, without the `backup` profile: `pg_dump` to the same bucket. `list` and `fetch` serve the restore drill. A failed backup posts to `JUDGE_ALERT_WEBHOOK` (from `.env.deploy`, else `.env`). |
| `scripts/alert.sh` | Sourced by `scripts/refresh-data.sh`, `scripts/backup-db.sh` and `scripts/deploy.sh`: posts one line to the webhook, passing the URL on stdin so it never shows in `ps`. |
