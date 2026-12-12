---
title: The HTTP API
description: POST /api/judge with a curl example, every reply shape and status code, the public feed and dashboard reads, and the admin API.
sidebar:
  order: 3
---

The HTTP interfaces serve these routes on `API_ADDR`:

- `POST /api/judge` and `POST /api/calls/{id}/feedback`, on with the `--api` role (the
  compose service runs it unless `JUDGE_ROLES` leaves it out).
- `GET /api/health` and `GET /api/about`, served whenever any of `--api`, `--web` and
  `--mcp` is on.
- `GET /api/feed` and `GET /api/calls/{id}`, the public feed, and `GET /api/stats`, the
  public dashboard, on with `--web` unless `JUDGE_FEED=false`.

With `--web`, any other path under `/api/` is a `404` with a JSON `error` body rather than
the web app's page.

There is no authentication. The API is the anonymous interface, bounded by a per-address
rate limit, the concurrency slots and the spend cap. It sends no CORS headers, so call it
from a server or from the bundled web app, not from a browser page on another origin.

## `POST /api/judge`

```sh
curl -s http://localhost:8787/api/judge \
  -H 'Content-Type: application/json' \
  -d '{"question": "Does deathtouch work with trample?"}'
```

| Field | Type | |
| --- | --- | --- |
| `question` | string, required | Not blank, at most 1000 characters. `[[Full Card Name]]` matches that exact card. |
| `session_id` | UUID, optional | Questions sharing one share history, so a follow-up works. Generate it on the client. Without one the question stands alone. |
| `pins` | array, optional | Resolved ambiguities, at most 8: `{"span": "<as the ambiguous reply gave it>", "name": "<the full name chosen>"}`, each string at most 200 characters. |
| `reply_to` | UUID, optional | The `call` of a stored answer: ask the question as a [reply](#replies) to it. |
| `locale` | string, optional | The language for the reply's `message`s and citation `label`s, as a language tag such as `en-GB`. When it names no language the instance speaks, the `Accept-Language` header decides, then `JUDGE_LOCALE`. `kind` codes are never translated. The answer itself is English. A body that does not read is answered in `Accept-Language`'s language, then `JUDGE_LOCALE`, since its `locale` was not read. |

An answer takes twenty to forty-five seconds. Every reply to a `POST` is JSON tagged by
`kind`, including a request that cannot be read, which gets an `error` with a 4xx status
(table below).

```json
{
  "kind": "answer",
  "answer": "Yes. With deathtouch, one damage is lethal damage, so …",
  "confidence": "high",
  "source": "cr",
  "cr_version": "20260819",
  "citations": [
    {
      "kind": "rule",
      "label": "702.19b",
      "url": "https://yawgatog.com/resources/magic-rules/#R70219b",
      "quote": "…"
    }
  ],
  "cards": [{ "name": "Dark Confidant", "url": "https://scryfall.com/search?q=oracleid%3A…", "status": "released" }],
  "call": "0d3f…",
  "depth": 1
}
```

| `kind` | Status | Fields | Meaning |
| --- | --- | --- | --- |
| `answer` | 200 | `answer`, `confidence` (`low`/`medium`/`high`), `source` (`cr`/`commander`), `cr_version` (`YYYYMMDD`), `citations`, `cards`, `call`, `depth`, `reply_to` | A validated verdict. `call` is the stored call's id, to rate it, reply to it or open `/calls/<id>`; `null` when the store failed to keep it. `depth` is the call's place in its conversation (1 for a question), and `reply_to` is there only on a reply ([Replies](#replies)). The other kinds store no call. Every citation's `quote` was checked verbatim against its source. A citation's `kind` is `rule`, `ruling`, `oracle_text`, `legality` (a card's status in a format, quoted as `Modern: banned`) or `prior_call`; its `label` is for display and may be translated. `url` is `null` for a prior call, which has no public page. Each of `cards` is `{"name", "url", "status"}`: `status` is `released`, `previewed` (not out, and the loaded CR is its set's update) or `unreleased` (not out, and the CR may not cover it: show a note naming it). |
| `ambiguous` | 200 | `spans`: `[{"query", "choices", "truncated"}]` | A name matched several cards. Ask again with the same `question` and a `pins` entry per span. At most five `choices` each; `truncated` says there were more. |
| `not_found` | 200 | `names` | Card names that matched nothing. |
| `error` | 200 or 4xx | `message` | 200 for a question the judge declined or could not answer: out of scope, no verified answer, the spend cap. 400 for a body that is not JSON or a request over the limits above, and for a `reply_to` where replies are off or the conversation is full. 404 for a `reply_to` that names no call the public pages show. 413 for a body over 2 MB, 415 for a missing `Content-Type` or one that is not JSON (`application/json` or `application/*+json`), 422 for JSON of the wrong shape (a missing `question`, a `session_id` that is not a UUID). |
| `busy` | 429 | `message` | Every judge slot is taken (`JUDGE_CONCURRENCY`). Retry shortly. |
| `rate_limited` | 429 | `message` | This address used up its window (`API_RATE_LIMIT` per `API_RATE_WINDOW_SECS`). |
| `maintenance` | 503 | `message`, `retry_after_secs` | The instance is migrating its database for a major upgrade, usually for a minute or two. Nothing was asked and nothing was counted against the window: send the same request again after `retry_after_secs` (also in the `Retry-After` header). |

The "did you mean?" round trip is stateless. The server keeps nothing between the
`ambiguous` reply and the question asked again with `pins`:

```sh
curl -s http://localhost:8787/api/judge -H 'Content-Type: application/json' -d '{
  "question": "Can Tibalt be my commander?",
  "pins": [{"span": "Tibalt", "name": "Tibalt, the Fiend-Blooded"}]
}'
```

### Replies

A question sent with `reply_to` is a reply to that stored call. `GET /api/about` says
whether it can be: `reply_depth` is how many calls one conversation may hold, the first
question counted, and 1 means replies are off. A call can be replied to while its `depth`
is below `reply_depth`.

```sh
curl -s http://localhost:8787/api/judge -H 'Content-Type: application/json' -d '{
  "question": "My friend says the damage still gets through. Are you sure?",
  "reply_to": "0d3f…"
}'
```

- The conversation the call ends is the question's context: its questions, answers,
  citations and cards. `session_id` history is not read for a reply.
- The reply is checked against the rules like any question. What it claims is not taken
  as true, and an earlier answer that was wrong is corrected.
- The answer's `citations` are the ones the reply adds. What the earlier answers cited is
  not repeated, so the list may be empty. Show it with the conversation
  (`GET /api/calls/{id}`).
- The answer carries `reply_to` (the call replied to) and `depth`. A reply cannot be
  rated: `POST /api/calls/{id}/feedback` answers 404 for one.
- A reply is limited like a question: the same window, the same slots, the same spend
  cap.
- Every call of the conversation must be one the public pages show. A private call, or
  one older than `JUDGE_FEED_DAYS`, is a 404.

## `GET /api/health`

`200 ok` when the database answers within three seconds, `503` with the reason when it
does not, or while a major upgrade migrates the database (`maintenance: …`). The compose
healthcheck and the tunnel's start condition use it.

## `GET /api/about`

The source offer and the operator contact as JSON: `program`, `repository`, `commit`,
`commit_url`, `dirty`, `license`, `license_name`, `license_url`, `copyright`,
`operator_email`, `operator_discord` and a ready-to-show `notice`. The web app's footer is
built from it. `locale` is the instance's language (`JUDGE_LOCALE`), which `notice` is
written in, and `locales` every language its replies can be in. `feed` says whether this
listener serves the feed, `ratings` whether it takes ratings
(`POST /api/calls/{id}/feedback`) and `public_feedback` whether raters' comments are shown
on the public pages (`JUDGE_PUBLIC_FEEDBACK`). `stats` is `null` where the dashboard is not served, and
otherwise says what it shows beyond the counts: `{"cost": false, "models": false}`
(`JUDGE_PUBLIC_COST`, `JUDGE_PUBLIC_MODELS`). `reply_depth` is how many calls one
conversation may hold (`JUDGE_REPLY_DEPTH`); 1 means `POST /api/judge` takes no `reply_to`.

`freshness` says what the instance's data is:

- `cr_version`: the Comprehensive Rules release loaded, as `YYYYMMDD`, or `null` with no
  rules loaded.
- `refreshed_secs_ago`: seconds since the latest successful data refresh finished, or
  `null` when none is recorded.
- `last_refresh_failed`: whether the latest refresh failed.

`freshness` itself is `null` when the database does not answer within two seconds. The
rest of the reply is served regardless, and the endpoint never fails over it. On a schema
without the run table (migrations pending) only `cr_version` is read: `refreshed_secs_ago`
is `null` and `last_refresh_failed` is `false`. The read is cached for a minute, so the
answer can trail a refresh, or an outage, by up to 60 seconds. The age is advanced to the
moment of the reply. `GET /api/health` does not look at freshness: stale data is not an
outage.

```json
"freshness": {"cr_version": "20260925", "refreshed_secs_ago": 10800, "last_refresh_failed": false}
```

## `GET /api/feed`

A page of answered calls not asked private, newest first, 20 at a time:

```sh
curl 'http://localhost:8787/api/feed?interface=discord'
```

```json
{"entries": [{"id": "…", "asked_at": "2026-10-18T12:00:00Z", "interface": "discord",
  "asker": "alice", "question": "…", "answer": "…", "confidence": "high", "source": "cr",
  "cr_version": "20260925", "citations": [{"kind": "rule", "label": "702.19b", "url": "…", "quote": "…"}],
  "cards": [{"name": "…", "url": "…", "status": "released"}],
  "ratings": {"discord": {"correct": 2, "incorrect": 0},
              "web": {"correct": 1, "incorrect": 3}, "judge": null},
  "retired": null}],
 "next": "1760788800000000.0d3f…"}
```

The query parameters are all optional:

- `cursor`: the previous page's `next`. `next` is `null` on the last page.
- `interface`: `discord`, `web`, `mcp`, `cli`, `agent_session`, or `agent` (MCP and
  `judge-cli` before 2.0.0, which were not told apart).
- `user`: a Discord username, with or without `@`.
- `q`: text to search for, at most 100 characters: a call matches when its question,
  its answer or its asker's username contains it, ignoring case. A mention in the text
  is searched as the feed shows it (`@…`), so it never matches an id.
- `locale`: the language of the citation labels and messages, ahead of `Accept-Language`.

`asker` is `null` for an anonymous call. Asker ids are never sent. `ratings` counts
Discord's and the web's ratings apart: only Discord's shape later answers, and the web
app shows the web's only when its reader asks. `ratings.judge` is the latest rating by a
member with the judge role (`correct` or `incorrect`), or `null`. With
`JUDGE_PUBLIC_FEEDBACK=true` an entry also has `comments`, oldest first, never with who
wrote them:

```json
"comments": [{"rater_kind": "discord", "score": "incorrect",
              "comment": "Bob here is Dark Confidant, not Bob Jr.",
              "tags": ["correction", "wrong_card"]}]
```

- `rater_kind` is `discord` or `web`, and `score` is `correct` or `incorrect`.
- `tags` are what the comment is filed under: `correction`, `additional_context`,
  `bad_citation`, `wrong_card`, `misread_question`, `wrong_refusal`, `outdated` or
  `other`. It is empty for a comment nothing has tagged, which happens only where the
  operator turned tagging off.
- `comment` is as written except that user and role mentions become `@…`, channel
  mentions `#…`, and `@everyone` / `@here` carry a zero-width space after the `@`.
- Left out: a comment still waiting for its tags, one tagged `spam`, `harassment` or
  `junk`, and one whose queue item the operator dismissed.

Without the setting there is no `comments` field. Web counts are anonymous and
trivially inflated (any new session is a new rater), which is why the web app hides them
by default. `retired` is why the call no longer serves as an example, or `null`.

Replies are entries like any other, with three fields that place them: `depth` (1 for a
question, 2 for a reply to one), `reply_to` on a reply only (`{"id", "question"}`: the
call it replies to and that call's question) and `replies`, how many public replies were
made to the entry directly. A reply's `citations` are the ones it adds to the earlier
answers', and its `ratings` are always empty. A reply is as old as its conversation: it
leaves the feed when the first question passes `JUDGE_FEED_DAYS`.

A query that does not parse is a `400` `error`.

## `GET /api/calls/{id}`

One entry, in the same shape, with the rest of its conversation in two more fields:

- `earlier`: the calls it follows, the first question first. Empty for a question.
- `later`: every reply under it, at any depth, oldest first, at most 50. Each one's
  `reply_to` says which call it replies to. A reply stored by an agent session is not
  among them, and not in `replies`: it has its own entry and page.

A private call, a call older than `JUDGE_FEED_DAYS` and an id that names nothing are the
same `404` `error`.

Both routes answer `429` `rate_limited` past 120 reads a minute per address (a window of
their own, apart from the questions') and `503` `maintenance` while a major upgrade
migrates.

## `GET /api/stats`

The public dashboard: counts of the calls and runs not asked private, within
`JUDGE_FEED_DAYS`, over a range of UTC days.

```sh
curl 'http://localhost:8787/api/stats?days=90&interface=discord'
```

```json
{"from": "2026-07-23", "to": "2026-10-20", "questions": 41, "askers": 12,
 "interfaces": [{"interface": "discord", "questions": 41}],
 "by_day": [{"day": "2026-07-23", "discord": 0, "web": 0, "mcp": 0, "cli": 0,
             "agent_session": 0, "agent": 0}, …],
 "outcomes": {"answered": 41, "ambiguous": 6, "not_found": 2, "out_of_scope": 1,
              "refused": 0, "failed": 1},
 "ratings": {"discord": {"correct": 9, "incorrect": 3},
             "web": {"correct": 3, "incorrect": 4}},
 "categories": [{"category": "combat", "name": "Combat",
                 "label": "Combat: attacking, blocking, damage assignment", "questions": 9}, …],
 "cards": [{"id": "…", "name": "Blood Moon", "questions": 4}, …],
 "top_askers": [{"name": "alice", "questions": 7}, …]}
```

The query parameters are all optional:

- `from`, `to`: the first and last day, `YYYY-MM-DD` (UTC). `to` defaults to today.
- `days`: without `from`, the number of days ending on `to`, 1 to 366 (default 30). A
  range covers at most 366 days.
- `interface`: as the feed's.
- `user`: a Discord username, with or without `@`.
- `model`: only calls whose run billed this model. Only where models are shown; anywhere
  else it is a `400`, never ignored.
- `locale`: the language of the messages, ahead of `Accept-Language`.

`by_day` lists every day of the range, oldest first. `from` starts no earlier than the
window when `JUDGE_FEED_DAYS` is set, and `window_days` then gives it. `outcomes` counts
the runs that finished in the range: `failed` is every failure of the pipeline (a citation
that never validated, the spend cap, an upstream error), and a run whose caller went away
is in none. Runs record no asker, so with `user` it is `null`. `ratings` are the ratings
of these calls, Discord's and the web's apart. `categories`, `cards` and `top_askers` list
ten each, commonest first. A category has a short `name` and a `label` that says what it
covers.

With `JUDGE_PUBLIC_COST=true` the reply also has `cost`: `{"usd", "questions",
"per_question_usd", "estimated"}`, what these calls' runs cost (`questions` counts the
ones with a recorded run; `estimated` when any charge is a worst case). With
`JUDGE_PUBLIC_MODELS=true` it has `models`: `[{"model", "answered", "extracted"}]`, the
calls each model answered and read. Without the setting the field is absent.

The route answers `429` `rate_limited` past 30 reads a minute per address (its own
window), `503` `busy` when two reports are already being read and a third has waited five
seconds or when a report takes longer than five seconds to count (ask for a shorter range
or a filter), and `503` `maintenance` while a major upgrade migrates. A query that does
not parse, a reversed range, one longer than 366 days or one that ends before the
`JUDGE_FEED_DAYS` window is a `400` `error`.

## `POST /api/calls/{id}/feedback`

Rate a call, anonymously, as a browser session. Served wherever `POST /api/judge` is
(the `--api` role).

```sh
curl -s http://localhost:8787/api/calls/0d3f…/feedback -H 'Content-Type: application/json' -d '{
  "session_id": "6f1c…", "score": "incorrect",
  "comment": "It read Bob as Bob Jr. The trigger is on Dark Confidant."
}'
```

```json
{"kind": "rated", "score": "incorrect", "replaced": null,
 "message": "Recorded your rating: Incorrect. The operator reads your comment beside the answer."}
```

| Field | Type | |
| --- | --- | --- |
| `session_id` | UUID, required | The rater. One rating per call and session; the web app sends the tab's session id. |
| `score` | `correct` or `incorrect`, required | |
| `comment` | string, optional | What the rater has to say, on either score: at most 2000 characters, no control characters but line breaks and tabs. Blank is none, with one exception: a blank `comment` with `"replace": true` removes the comment from the session's own `correct`. |
| `name` | string, optional | A name to sign the comment with, which the operator sees, at most 100 characters. Refused without a comment. |
| `replace` | boolean, optional | `true` confirms replacing what the session has on the call. |
| `locale` | string, optional | As `/api/judge`'s. |

Unknown fields are refused, and the body may be at most 32 KiB.

| `kind` | Status | Fields | Meaning |
| --- | --- | --- | --- |
| `rated` | 200 | `message`, `score`, `replaced` | Stored. `replaced` is the score of the rating it replaced, or `null`. A comment added to, changed on or removed from the session's own `correct` answers `"replaced": null`: the rating was not written again. |
| `already_rated` | 200 | `message` | `correct` over `correct` with nothing to change: nothing was written. |
| `confirm` | 409 | `message`, `earlier` (`{"score", "commented"}`) | The request would change what the session has on the call. Nothing was written; send the same body with `"replace": true` to do it. `earlier` is the rating on record: its `score`, and whether it has a comment. |
| `error` | 400, 404, 413, 415 | `message` | A body that does not read or breaks a rule above (400), a call that is private, older than `JUDGE_FEED_DAYS` or missing (one 404), a body over the limit (413). |
| `rate_limited` | 429 | `message` | 30 ratings per address per ten minutes, a window of its own. |
| `error` | 500 | `message` | The rating could not be stored or checked just now; nothing changed. Try again. |
| `maintenance` | 503 | `message`, `retry_after_secs` | As `/api/judge`'s. |

The server decides what a request does from the rating the session already has:

| On record | Request | Without `replace` | With `"replace": true` |
| --- | --- | --- | --- |
| nothing | any | `rated` | `rated` |
| `correct`, no comment | `correct`, no comment | `already_rated` | `already_rated` |
| `correct`, no comment | `correct` with a comment | `rated`: the comment is added | the same |
| `correct` with a comment | `correct`, no `comment` field | `already_rated` | `already_rated` |
| `correct` with a comment | `correct`, `"comment": ""` | `already_rated` | `rated`: the comment is removed |
| `correct` with a comment | `correct` with the same comment | `rated`: nothing is written | the same |
| `correct` with a comment | `correct` with another comment | `confirm` | `rated`: the comment is replaced |
| `correct` | `incorrect` | `confirm` | `rated`, `"replaced": "correct"` |
| `incorrect` | `correct` or `incorrect` | `confirm` | `rated`, `"replaced": "incorrect"` |

Without `replace` a first rating is written only if the session still has none, so two
requests racing from one session cannot replace each other unasked. A comment for a
`correct` is written onto the rating alone, and only while it is still `correct`. A
comment is removed from a `correct` only by a request that says so, a blank `comment`
with `"replace": true`: a `correct` that names no comment changes nothing, so a
confirmation sent late cannot drop a comment written since. A comment that repeats
the one on record word for word needs no confirmation, so a request sent again after
a lost reply gets the same `rated`.

The rating stores the address the limits bucket on (`API_CLIENT_IP`; never
`X-Forwarded-For`) and the `User-Agent`, both cleared after `FEEDBACK_IP_DAYS`. A
rating with a comment opens an item in the operator's feedback queue, and unless the
operator turned it off a model files the comment under tags. Web
ratings never count toward the examples later answers see. `JUDGE_FEED=false` does not
turn rating off: the id of an answer reaches only whoever asked it. `GET /api/about`
says `"ratings": true` where the route is served, and `"public_feedback": true` when
comments are shown publicly, so a form can tell the rater. The `rated` message says so
too.

## Admin API

The operator's reads, and the feedback queue's three writes, are served by the `--admin`
listener only (`ADMIN_ADDR`, loopback), never on this one, which answers `/admin` paths
`404`. Every route takes `Authorization: Bearer <ADMIN_TOKEN>` and answers `401` without
it; replies carry `Cache-Control: no-store`, and an error is the same
`{"kind": "error", "message"}`.

| Route | Returns |
| --- | --- |
| `GET /admin/api/about` | `{locale, locales}`: the instance's language (`JUDGE_LOCALE`), which the admin pages speak when the browser's languages have none of `locales`, as these routes' messages do (`Accept-Language`, then `JUDGE_LOCALE`). |
| `GET /admin/api/calls?cursor&interface&asker&model&private&q` | `{calls, next, models}`: every stored call, private ones included, newest first, 50 a page. `asker` is a Discord username or user id, `private` is `true` or `false`, `models` lists every chat model a run has billed. |
| `GET /admin/api/calls/{id}` | One call whole, its citations labelled as an answer's are, with `ratings` (`user`, `kind`, `name`, `score`, `judge`, `at`, `comment`, `tags`, `tagged_by`) and `runs` (outcome, retry, tool round, `charges`). `404` for an id with no call. |
| `GET /admin/api/queue?cursor&status&tag&unwanted&interface&rater` | `{items, next}`: the feedback queue, every rating given a comment, newest first (by when each was opened or reopened), 50 a page. `status` is `open`, `resolved` or `dismissed`; `tag` a tag id (below); `rater` `discord` or `web`. Items tagged nothing but `spam`, `harassment` or `junk` are left out unless `unwanted=true` or `tag` names one of the three; an item also tagged something else is listed. |
| `GET /admin/api/queue/{id}` | `{item, call}`: one item and its call whole, as above. `404` for an id with no item. |
| `POST /admin/api/queue/{id}/resolve` | Body `{"note": "…", "fixed_by": "…"}` (`note` 1 to 2000 characters, `fixed_by` optional, up to 200): the item closed as fixed, as it now stands. `400` for a bad body, `404` for no item. |
| `POST /admin/api/queue/{id}/dismiss` | The same body: the item closed with nothing to fix. |
| `POST /admin/api/queue/{id}/tags` | Body `{"tags": ["correction", "wrong_card"], "seen": "2026-12-12T09:30:00.000001Z"}`: the item, its comment filed under these tags in place of the ones it had, `tagged_by` `operator`. `tags` needs at least one. `seen` is optional: the item's `commented_at` as you read it, and the tags are written only if the comment is still that one. `400` for a bad body, `404` for no item, `409` when the item has no comment or the comment was replaced since `seen`. |
| `GET /admin/api/failures?limit` | `{failures}`: the newest failed calls (default 50, at most 100). |
| `GET /admin/api/usage?days&from&to&interface&asker&model` | The report `judge-cli stats` prints: the dashboard's fields over every call, private ones included, with `by_day[].private`, `cost` and `models` always present; then `days`, `private`, `failed_calls`, `usd`, `spend_by_day`, `spend_by_month` (the ledger: every process, chat and embeddings, unfiltered), `budget` (`period`, `cap_usd`, `recorded_at`, `period_start`, `spent_usd`, `left_usd`: the period and cap the instance's ledger-keeping processes last recorded, all `null` when none has; the last three `null` for a `process` cap), `run_stats` (`runs`, `usd`, `outcomes` by id, `refused_at_cap`, `by_model`, `by_interface`, `by_stage`, `usd_per_answer`, `latency`, `most_expensive`; `null` with `asker`), `retired_calls`, `lowest_rated`, `feedback`, `refresh_runs`. The range and filters are the public route's, `asker` a Discord username or user id. A report that runs past a minute is a `503` `error`. |

A queue item:

```json
{"id": "…", "call": "…", "status": "open", "opened_at": "2026-12-12T09:30:00Z",
 "resolved_at": null, "note": null, "fixed_by": null,
 "score": "incorrect", "comment": "It read Bob as Bob Jr.",
 "commented_at": "2026-12-12T09:30:00.000001Z",
 "tags": ["correction", "wrong_card"], "tagged_by": "model", "tag_wait": "none",
 "rater_kind": "web", "rater": "web:6f1c…", "rater_name": null, "judge": false,
 "ip": "203.0.113.7", "user_agent": "…", "rated_at": "2026-12-12T09:30:00Z",
 "interface": "web", "private": false, "question": "…", "retired": null}
```

- `tags` are from `correction`, `additional_context`, `bad_citation`, `wrong_card`,
  `misread_question`, `wrong_refusal`, `outdated`, `spam`, `harassment`, `junk` and
  `other`, and empty until the comment is tagged.
- `tagged_by` is `model`, `operator` or, on a rating from before 3.0, `rater`; `null`
  until the comment is tagged.
- `tag_wait` is `pending` while the comment waits for the tagging model, `failed` once
  the model was given up on (the comment then waits for your tags), and `none`
  otherwise. A comment that waits is not shown on the public pages.
- `comment` is `null` once the rater rated again without one (an item with your note
  stays), and on a rating from before 3.0 that chose a category and wrote nothing.
- `usage`'s `feedback` counts the items per tag: `[{"tag", "open", "resolved",
  "dismissed"}]`, every tag listed, then a `"tag": null` row for untagged items when
  there are any. An item with two tags is in both rows, so the rows
  add up to more than the items there are.

They answer `503` `maintenance` while a major upgrade migrates. The pages that read them
are the [web app's admin pages](../../using/web/#admin-pages).

## MCP

`/mcp` is a separate interface with its own credential. See [Agents](../../using/agents/).
