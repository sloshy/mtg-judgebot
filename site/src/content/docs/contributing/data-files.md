---
title: Data files
description: The YAML files that shape the bot without code changes, and how each is loaded.
sidebar:
  order: 2
---

Four files in the repository are data the bot depends on. Pull requests that improve them
are welcome.

| File | What it is | How it is used |
| --- | --- | --- |
| `data/aliases.yaml` | Card nicknames | Loaded into the database |
| `data/notes.yaml` | Notes on hard cards | Loaded into the database |
| `data/categories.yaml` | Question categories | Compiled into the binary, and loaded |
| `eval/gold.yaml` | Reference questions | Drives the evaluation |

## `data/aliases.yaml`: nicknames

A flat mapping of nickname to canonical card name: `bob: Dark Confidant`,
`goyf: Tarmogoyf`, `t3feri: Teferi, Time Raveler`.

- Aliases are lowercased on load. Each must match a current card name or face name,
  ignoring case.
- Nicknames that could mean several cards (the Tron lands, "karn", "emrakul",
  "sheoldred") are left out, so the user gets a "did you mean…?" prompt.
- The resolver also tries an alias with a trailing possessive stripped ("bob's"), and as
  a suffix.

The list is compiled into the binary. After an edit, rebuild and run
`judgebot ingest aliases`, which loads the built-in copy with the operator's changes over
it (as `init` and the scheduled refresh do). An operator who wants a nickname of their own
loads a file of changes and does not edit this one ([Reloading](#reloading)).

## `data/notes.yaml`: nightmare cards

Hand-written Markdown notes keyed by card name. They cover cards whose interactions the
rules text alone explains badly: Blood Moon, Urborg, Humility, and their kind. Whenever a
note's card is recognised in a question, the note is added to what the model reads.

Notes are hints. The Comprehensive Rules still govern, and a note cannot be cited. A note
should cite rule numbers so the model can quote the rules rather than the note: the rules
it names go first in what the model reads, up to eight of them and 12,000 bytes across all
the question's notes, in the order named. Name the deciding rules first, and check the
numbers after each Comprehensive Rules release. A note can
also settle a card the rules text and rulings leave open, such as Academy Manufactor's
"one of each".

Loading works as for aliases: rebuild, then `judgebot ingest notes`.

## `data/categories.yaml`: the taxonomy

The categories a question is sorted into, each with the CR sections always shown to the
model for it. `crates/core/build.rs` generates the `Category` enum from this file at build
time. Editing it means a recompile, and every `match` over the enum has to be updated.

The extractor must return a first (primary) category. An empty classification fails the
model's output schema. The 12 rules of the primary category that best match the
question come early in the retrieved material, and the rest after the search results.

### Sections

A category names its CR text by title, never by number. A CR release that inserts a
section moves every later number, and the titles stay. The numbers are looked up in the
loaded CR at each CR load and each refresh. An entry of `sections` is one of:

| Entry | Names |
| --- | --- |
| `Split Cards` | A whole section. |
| `{ part: Zones, section: General }` | A section whose title several parts use. `General` is the first section of every part. |
| `{ section: Keyword Abilities, rule: Lifelink }` | One rule, by its title. |
| `{ section: Commander, number: "5" }` | One rule or sub-rule that has no title, by its number inside the section. Quote it. |

The build rejects a rule number written where a title belongs. Whether a title exists is
known only where a CR is loaded, so that is checked by the load:

- An entry that names nothing is left out of its category. The load that first finds it
  logs it at WARN, and every refresh lists it at INFO. The category's other entries
  still apply.
- A section a new release adds that no category names is logged at WARN. Whether a
  category should include it is a decision for this file.
- The scheduled refresh sends both to `JUDGE_ALERT_WEBHOOK`, at most once each.

A numbered entry (`number: "5"`) is checked only for existing. A release that inserts a
rule before it inside its section moves it without a report, so prefer a title wherever
the rule has one.

After editing the file, run `judgebot ingest rules latest` against a loaded database and
read its log: `taxonomy entries that name nothing in the loaded CR` lists every entry
that did not resolve.

## `eval/gold.yaml`: the gold set

Rules questions, adversarially verified except eight: two whose reference answers are a
human correction of reported wrong answers, two about unreleased cards, two about format
legality and two about printed stats and colors. Each question has:

- The cards it mentions and the categories expected.
- Its `source` (`CR`, `Commander`, `Tournament` or `OutOfScope`), or a list when more
  than one is correct (`[Commander, CR]` for a question about Vintage and Commander).
  The first is the one the gold extraction uses. The sources in a list must agree on
  whether the bot answers.
- The rule ids a correct answer must cite (`decisive_rule_ids`), which recall is scored
  on, and background rule ids a good answer may leave out (`supporting_rule_ids`). An id
  is in one list or the other, and the retrieval gate counts both.
- Alternate ids that state the same fact (`equivalent_rule_ids`, keyed by an id from
  either list).
- A reference answer.

Rule ids **must be quoted** (`'614.12'`). Unquoted, YAML reads `702.10` as a float and
drops the zero, so the loader rejects unquoted ids.

- `judge-eval recall` checks retrieval against it for free.
- `judge-eval answer` runs the full pipeline (about $2.30 for the set).
- `judge-eval grade` has a model grade each answer against its quotes and the reference
  answer (about $0.55 for the set). A grade made against a reference since edited is
  made again.
- `rescore` re-scores citation recall in stored runs after an edit.

Extend it when adding capability, and re-verify rule ids on each CR release.

## Reloading

The database's lists are always built from two parts: the copy in the binary, and the
operator's changes, kept in their own table. The scheduled refresh's `lists` step builds
them again whenever the result would differ, so an edit merged here reaches every
deployment on its first refresh after the upgrade, and an operator's own entry still wins.
The operator's side is described in the
[deployment guide](../../self-hosting/deployment/#curated-lists).

A list loaded by a 2.x release does not say which entries are the operator's. The first
load converts it: an entry that the binary's copy or an earlier release's has is taken as
built-in, and any other becomes one of the operator's changes.

The earlier copies are `data/legacy/`, listed in `LEGACY` in
`crates/bot/src/ingest/aliases.rs` and `notes.rs`. **A change to a list's entries (not
only its comments) copies the file as it was before the change into `data/legacy/` and
appends it to `LEGACY`**, so that converting a list
from that release does not take its old entries for the operator's.
