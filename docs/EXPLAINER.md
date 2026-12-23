# MTG Judge Bot explainer

An explainer for a programmer who is comfortable with web services and SQL but new to
language models in production, embeddings, and vector search. It describes what the
application does and walks one question through it. It then explains each technique, lists
what goes wrong in a system like this and how this one handles it, and closes with the
technology choices and the reasons behind them.

`docs/ARCHITECTURE.md` is the terse, kept-current reference, and this document is the
walkthrough. Where the two disagree, the code wins, then ARCHITECTURE.md.

---

## 1. What it does

A user in a Discord server (or in a web app, or an AI agent over MCP) asks a
Magic: The Gathering rules question:

> Does bob's trigger still happen if he dies in response to it?

The bot answers with the ruling first, then the reasoning, with rule numbers.
Every answer carries **citations**. Each citation is a short verbatim quote from one of
four kinds of source:

- a numbered rule in the **Comprehensive Rules** (the CR, a large text file Wizards publishes),
- a **Scryfall ruling** (official card-specific clarifications),
- a card's current **Oracle text** (its official wording, which changes through errata),
- a **prior call** the bot itself made earlier that users rated well.

Discord users rate each answer *Correct* or *Incorrect*, and so, anonymously, can web
visitors. Ratings never make the bot "learn" in the model sense. Discord's decide which
old answers the model sees later as examples, and nothing else. The web's are only
counted and shown. Either rating can come with a comment in the rater's words, which
goes to the operator's feedback queue and never to the model that answers.

The system is one Postgres database, a handful of Rust binaries, two paid APIs
(a chat model for reasoning, an embedding model for search), and a daily data refresh the long-running processes run themselves.

---

## 2. Limits of a bare model

A large language model already "knows" a lot about Magic. Asking it directly fails in
three ways that matter for a judge bot:

1. **It is confidently wrong.** Rule numbers get invented, old Oracle text gets quoted as
   current, and a plausible paragraph looks the same as a correct one.
2. **Its knowledge is frozen.** New sets, keywords and errata arrive monthly. The CR is
   renumbered a few times a year.
3. **Nobody can check it.** An answer without a pointer into the rules text cannot be
   verified by the asker or by a human judge.

The standard remedy is **retrieval-augmented generation** (RAG). Before asking the model,
look up the relevant source material yourself and hand it to the model. Tell the model to
answer *only* from that material. This bot is a RAG system with two additions that most
RAG systems skip:

- **Citation validation.** The model must quote its sources, and the program checks that
  every quote is a substring of the source it names. A failed check rejects the answer.
- **Card lookup before search** (entity resolution). Card names are looked up in a table,
  not searched for by meaning. "bob" must become one card, *Dark Confidant*, or the user
  must be asked.

---

## 3. One question, end to end

Take the question above. The steps below happen in order. The pipeline lives in
`crates/core/src/judge.rs`. Each step is a trait (a "port") defined in core and implemented
by an adapter in `crates/bot`.

### Step 1: Extraction and classification

This step is one cheap model call. The bot sends the question, plus the last five Q&A pairs
in the same thread, to the chat model with a small system prompt
(`crates/bot/src/prompts/extract_system.md`, the taxonomy filled in from
`data/categories.yaml`) and a **JSON schema** for the reply. The model returns:

```json
{
  "card_spans": ["bob"],
  "concepts": ["dies in response to trigger", "leaves-the-battlefield trigger"],
  "primary": {"category": "triggered_abilities", "confidence": "high"},
  "secondary": [{"category": "zones", "confidence": "low"}],
  "source": "cr"
}
```

Three things happen in this call:

- **Card spans**, the words that name cards, are cut out of the sentence. Fuzzy name
  matching later sees `bob` alone. It never sees "trigger" or "response", which would
  otherwise fuzzy-match real cards.
- The question is **classified** into a fixed taxonomy of 25 categories that mirror the
  CR's structure (`data/categories.yaml`). `primary` is required. Up to two `secondary`
  guesses are kept. The categories drive the first retrieval source.
- The **source** says whether this is a rules question (`cr`), a Commander-format question,
  tournament policy, or off-topic. The last two stop here with a polite decline.

"Structured output" means the API constrains the model to emit JSON matching a schema.
The schema is generated from the Rust struct the reply is decoded into, so the two cannot
drift apart.

### Step 2: Card resolution

This step uses SQL and no model. Each span goes down a resolution order of increasingly loose
lookups and stops at the first step that answers:

1. hand-curated alias table (`bob` → Dark Confidant),
2. the same after stripping a possessive (`bob's`), also retrying the exact and short-name steps,
3. exact current name (also matches a single face of a two-faced card),
4. every name the card has ever been printed under (old names, errata'd names),
5. the part of a name before the comma (`Jace` → several Jaces → ambiguous),
6. the part after it, when it is two words or more (`Nimble Pilferer` → Ragavan), unless
   another card's name holds the same words (`Grand Arbiter` → Dovin, Grand Arbiter or
   Grand Arbiter Augustin IV? → ambiguous),
7. a nickname preceded only by printing words (`foil bob`),
8. trigram fuzzy match, for typos.

A span written in brackets, `[[Full Card Name]]`, skips that resolution order. The brackets say "this
exact name", so it is tried only against current and printed names, then the alias table.
An alias names one card for that exact spelling, so `[[bob]]` is Dark Confidant, as `bob`
is. A looser match is offered as a question, never taken as the answer. `[[bob's]]` asks
"did you mean Dark Confidant?". It asks nothing when the extractor already named Dark
Confidant from the same question. A near miss like `[[Dark Confidnt]]` offers the closest
spellings. Answers name the cards they resolved to ("Cards: …"), so the reader can see
what a nickname was taken to mean.

The resolver never guesses. If two or more cards remain, the result is `Ambiguous` and
Discord shows "Did you mean…?" buttons. If nothing matches, the result is `NotFound`. The
type system forces every consumer to handle all three outcomes.

Fuzzy matching uses Postgres's `pg_trgm` extension. A trigram is a three-letter window.
"bolt" is `{" b","bo","ol","lt","t "}`. Two strings are similar when they share many
trigrams, which tolerates typos without any model. The fuzzy step accepts a candidate in
two cases: it is alone with a strong score (0.7 or more), or it leads the runner-up by a
clear margin (0.15).

### Step 3: Retrieval

Now the bot assembles the "material": everything the model will be allowed to read. It runs
seven queries concurrently and unions the results into a `Context`:

- **CR rules**, from three retrieval sources (explained in §5): the curated subsections for the
  categories, a full-text keyword search, and a vector similarity search.
- **Scryfall rulings** for every face of every resolved card.
- **Glossary** entries whose term appears in the cards' Oracle text.
- **Nightmare-card notes**: hand-written explanations for cards like Humility whose
  interactions are counterintuitive.
- **Prior calls**: up to five earlier well-rated answers in the same categories about one of
  the same cards (any card, if none resolved).

The thread history is added to the context as well, so "what if it also had flying?" makes
sense. A reply to an answer (where the operator has turned replies on) gets the
conversation it continues instead: the question, the answers and what they cited.

### Step 4: Synthesis

This step is one expensive model call with one optional tool round. The context is rendered
into a long user turn under a character budget:

- 25 rule chunks,
- 30,000 characters of rules text,
- 20 rulings per card,
- 4 history pairs, with each earlier answer cut to 600 characters.

It is sent with the judge system prompt in `crates/bot/src/prompts/synth_system.md`. That
file is worth reading, because it is the contract between program and model.

The model may make **at most one** `lookup_rules` tool call to fetch rules the retrieval
missed ("I need 603.10"). Then it must answer with a JSON verdict:

```json
{
  "answer": "Yes. Dark Confidant's trigger ...",
  "confidence": "high",
  "category": "triggered_abilities",
  "citations": [
    {"kind": "rule", "id": "603.10", "quote": "Normally, objects that exist immediately after an event are checked..."},
    {"kind": "oracle_text", "card": "9f2c...", "face": 0, "quote": "At the beginning of your upkeep, reveal the top card"}
  ]
}
```

The other citation kinds are `scryfall_ruling` (`card`, `ruling`, `quote`),
`prior_call` (`id`, `quote`) and `legality` (`card`, `quote`): a card's status in a
format, quoted as one whole entry such as `Modern: banned`, for a question about whether a
card is legal in a format (D44).

### Step 5: Validation

For every citation the program checks two things. The id must name something that was in
the context, and the quote must be a substring of that source's text. If anything fails, or
the verdict has no citations, the model gets **one retry** with the rejection rendered
into the prompt ("your quote `...` was not found in 603.10"). A second failure is an error
reply.

The validated verdict is a different Rust type from the raw one. Only the validated type
can be saved or sent to Discord (§6).

### Step 6: Persist and reply

The call is stored with its question, answer, citations, the ids of everything in its
context, and the CR version it was answered under. Discord gets the answer with rule numbers
linked to a CR mirror, card symbols drawn as emoji, and two rating buttons, *Incorrect*
and *Correct*.

---

## 4. The data

Everything lives in one Postgres 16 database with two extensions: `pgvector` (vector
columns and indexes) and `pg_trgm` (trigram similarity). Migrations are in
`crates/bot/migrations/`.

| Table | Source | Refreshed | Notes |
|---|---|---|---|
| `cards`, `card_faces` | Scryfall bulk `oracle_cards` | daily | one row per Oracle identity, and faces hold the Oracle text |
| `printed_names` | Scryfall bulk `default_cards` | daily | every name ever printed, for old or errata'd names |
| `rulings` | Scryfall bulk `rulings` | daily | keyed by a hash of the content, so a re-import is the same ruling |
| `rules`, `glossary` | the CR `.txt` from Wizards | on release, detected daily | see chunking below |
| `card_aliases` | `data/aliases.yaml` and the operator's changes | when either changes, detected daily | nicknames |
| `card_notes` | `data/notes.yaml` and the operator's changes | when either changes, detected daily | nightmare cards |
| `curated_changes`, `curated_lists` | each alias or note load | with the list | the operator's changes to each list, and when it was loaded |
| `rule_sections` | the CR `.txt` from Wizards | with each CR load | each section's title and part |
| `categories` | `data/categories.yaml`, via the compiled enum | with each CR load and each refresh | category → CR sections, named by title in the file and stored as the numbers they have in the loaded CR |
| `calls`, `ratings` | every interface | continuous | answers and their votes |
| `embedding_space` | `ingest embed` | on switch | one row: which embedding model the vectors came from |
| `agent_sessions` | the agent surface | continuous | state for the step-by-step agent mode |

Scale is small: ~30k cards, ~2k rule chunks, well under 10k calls, so nothing here needs
a dedicated vector database.

### How the CR is chunked

A text file is useless to search until it is cut into pieces ("chunks"). Where to cut
matters more than any other choice in a RAG system, because a piece is what gets found,
what gets shown, and what gets cited.

The CR is a numbered hierarchy: section `702` (Keyword Abilities) → rule `702.19`
(Trample) → sub-rules `702.19a`, `702.19b`. The parser emits rows at **two granularities**:

- **Rule-level rows** (`702.19`): the body is the rule's own sentence plus every lettered
  sub-rule, each `Example:` paragraph directly under the line it belongs to. These are
  the search unit. They get embeddings and appear in retrieval results. A rule plus its
  sub-rules is usually one coherent idea of a few hundred words, the right size for a
  model to read in one piece.
- **Leaf rows** (`702.19b`): one line each, with `parent_id = 702.19`. These are the
  citation unit. A model that quotes sub-rule b should cite `702.19b`, not the rule above it.

Scoring and lookups treat a leaf and its parent as covering each other. No rows exist for
three-digit sections. Asking for `702` expands to every rule in it.

---

## 5. Retrieval

The bot combines three search techniques because each fails differently.

### Source A: category map

This source is structured and always on. The classifier put the question in
`triggered_abilities`. The YAML says that category maps to CR sections 603 and 113.3. Every
rule in those sections goes into the context. They are ranked
against the question by the same relevance score as source B: the best 12 come early, and
the rest follow the other two sources. The secondary categories' rules are ranked the same
way and come last.

It costs nothing and never misses when the classifier is right. It gives the model the
surrounding rules it needs even when the "obvious" rule alone is not enough. It fails when
the classifier is wrong or when the answer lives in a section nobody would file the
question under.

### Source B: full-text search

This source matches keywords, using Postgres's built-in full-text engine. Each rule row has a
generated `tsvector` column: the text split into words, lower-cased, reduced to word stems
("triggers" → "trigger"), with common words like "the" removed. The question is reduced the
same way, and a row matches if it contains any of those stems. Rows are ranked with BM25, a
relevance score computed in SQL from those stems. It counts the matching words, weights
rare words higher, and discounts long documents. Matches on concept phrases
from the extraction weigh double those on the raw question. The top 12 rows are taken.

This finds rules that share **vocabulary** with the question: "leaves the battlefield",
"in response", "upkeep". It is exact, cheap, and needs no external service. It fails when
the user and the CR use different words for the same idea ("dies" versus "is put into a
graveyard from the battlefield").

### Source C: vector similarity

This source matches meaning.

**Embeddings.** An embedding model is a neural network that turns a piece of text into a
list of numbers, a vector, typically 512 to 3072 floats long. This bot uses Voyage AI's
`voyage-3.5` at 1024 dimensions by default. The model is trained so that texts with similar
*meaning* land near each other in that space, whatever words they use. "Dies in response
to its trigger" and "an ability that triggers on leaving the battlefield resolves even if
the source is gone" should be neighbours even though they share almost no words.

**Similarity.** Two vectors are compared by **cosine similarity**: the cosine of the angle
between them, 1.0 for identical direction, 0 for unrelated. pgvector exposes this as the
`<=>` operator (cosine *distance*, 1 minus similarity, so smaller is closer). The source is
essentially:

```sql
SELECT ... FROM rules
WHERE parent_id IS NULL AND embedding IS NOT NULL
ORDER BY embedding <=> $question_vector
LIMIT 12
```

(The real query also restricts `id` to the `NNN.N` rule pattern.)

**Indexing.** Comparing the question against 2,000 rule vectors by brute force would be
fine at this scale. pgvector also provides an **HNSW** index (Hierarchical Navigable
Small World), a graph structure that finds approximate nearest neighbours quickly. It is
approximate, so it can occasionally miss the true nearest row. That is acceptable here
because the other two sources cover for it. The index is *partial*: it covers rule-level rows
only (`WHERE parent_id IS NULL`). Every row it returns is therefore one the query wants, and
no filter applied afterwards can shrink the result below the limit.

**Query versus document.** Voyage's API takes an `input_type` of `document` or `query`.
The model embeds a short question differently from a long passage so that the two match
up better. The ingest job embeds rules as documents. The retriever embeds the user's
question as a query.

**Cost and storage.** Embedding is paid per token, once per rule, at ingest time. A new CR
release re-embeds only the rules whose text changed. The loader nulls those embeddings and
the next refresh's `embed` step fills them. Each question costs one small embedding call.

The vector search has failures of its own. It matches by meaning, so it returns rules that
are *about* the same theme without being the one that decides the question. It cannot tell
`702.19` from `702.20` if their wording is similar. Its operational problems are listed in
§7.

### Source order

The sources are merged in priority order, and a rule found twice is kept once:

1. the rules named in the hand-written notes of the question's cards (at most 8,
   and 12,000 bytes),
2. the primary category's 12 rules most relevant to the question, by the same BM25 score,
3. full-text hits,
4. vector hits,
5. the rest of the primary category,
6. each secondary category.

The synthesis budget shows the model only the front of this list, so the order decides what
it reads. The secondary categories are trimmed first. The retrieval gate in the eval suite (`judge-eval recall`) requires that at least
90% of the gold set's expected rule ids appear in the context, and at least 75% in the part
the budget shows.

Whatever all three miss is left to the one `lookup_rules` tool round in synthesis. Having
read the material, the model can ask for rules by number once.

### Prior calls

The prior-call query is the feedback loop. Earlier answers are stored with their own
embedding (of the question). The prior-call query picks calls in the same categories, about at least one
of the same cards, not retired and not down-voted. It orders them by vector distance to the
new question. The rating is a **Bayesian-smoothed mean** of the Discord ratings (an
anonymous web rating is never counted): `(2.0 × 3 + Σ scores) / (3 + n)`.
A *Correct* counts 3 and an *Incorrect* 1, so that is "pretend there were three votes
halfway between the two before anyone voted". One *Correct* does not make a call look
perfect, and one *Incorrect* does not bury it. The latest rating from someone with the
Judge role overrides the crowd. Calls scoring under 1.5 are excluded: with five or more
votes on the crowd's score, at once on a judge's.

Prior calls are rendered after all CR material, as examples of how a question was
answered, and the prompt says they never outrank it.

---

## 6. Synthesis guardrails

### Structured output and one tool round

The model does not write free text for the program to parse. It fills a JSON schema derived
from the `Verdict` struct. The `lookup_rules` tool round is bounded to one by a
**typestate**:

- `Synth<Fresh>` can send and become `Synth<ToolRequested>`.
- `Synth<ToolRequested>` can fulfil the request and become `Synth<Final>`.
- `Synth<Final>` has no method that requests tools.

A second tool round is therefore code that does not compile.

The model can still *ask* for a second round, or send ids that are not rule ids. Neither
is fetched. Each is a typed rejection (`ToolMisuse`) and gets the one retry, with a notice
saying what the call allows. The retry may make the call itself only when the first one
could not be read, because then nothing was fetched.

### Citation validation

The validator (`crates/core/src/verdict.rs`) checks each citation against the context:

- The **reference must exist**: the rule id was shown or fetched, the ruling key was
  rendered under that card, the prior-call id was in the list, the Oracle face exists.
- The **quote must be a contiguous substring** of that source's text.

The most common rejection in practice was punctuation. The CR is typeset with curly
apostrophes (`doesn’t`) and em dashes. Models reliably retype them as ASCII (`doesn't`)
even when told not to. Rejecting a correct citation over one character wastes the only
retry. So the comparison (`crates/core/src/quote.rs`) maps each character to one plain
equivalent: curly quotes to straight, every dash to a hyphen, a non-breaking space to a
space. The leniency applies only while matching. What gets stored is the source's span,
not the model's string, so the database is byte-exact and later strict checks stay strict.
Case, word order and line breaks must still match, so a paraphrase is still rejected.

A verdict with no citations, or an answer under 40 characters, is rejected as empty. Two
fields the model could misreport, `source` and `cr_version`, are not in the model's
schema. The program stamps them from the extraction and the retrieved chunks.

### The validated type

`Verdict<Unvalidated>` is what JSON decodes into. `Verdict<Validated>` is the only type
`CallStore::persist` and the Discord renderer accept, and the only way to make one is
`validate()`. Serde's `Deserialize` is implemented for the unvalidated state only, so
decoding straight into the validated one does not compile, and deleting the check is a
type error.

### The retry

There is one retry, with a "Previous attempt rejected" notice showing the failing citation
and why. The retry starts with the tool disabled, so the model cannot spend another round.
Any rules the first attempt fetched are rendered regardless of budget. The first rejection
is logged at INFO so that when the second attempt also fails, the operator can read both.

---

## 7. Failure catalogue

The tables below list the failure classes this kind of system has. Each row says where the
handling lives, so you can read further.

### Model behaviour

| Problem | Handling |
|---|---|
| Model invents rule numbers or misquotes | citation validation, and the source's own span is stored (`core/verdict.rs`, `core/quote.rs`) |
| Model answers from memory instead of the material | system prompt ground rule 1, required citations, retry notice |
| Model pads with placeholder citations | the prompt forbids stubs. An entry that quotes nothing (blank, `"placeholder"`, a character or two) is dropped, and the rest of the answer is validated as usual. An answer with nothing but stubs is rejected, with the parse error shown back. A malformed entry that does quote something is still a typed rejection |
| Answer names a rule number it never cited ("per `605.3b`…") | every rule number in the prose must be covered by a rule citation: the id, its rule, or a sub-rule. Otherwise the attempt is rejected, and the retry is told to cite it or remove it |
| Model files a card's Oracle text as a ruling (the card has no rulings to cite) | still rejected, never relabelled. The retry notice names the kind it meant (`oracle_text`, with the card and face) instead of telling it to drop a good quote |
| Model calls the tool repeatedly | `Synth` typestate: one round, by type |
| Model's output is cut off at `max_tokens` | detected from the stop reason, retried once at medium effort, or low from medium |
| The model stops because its output could not be made to match the schema (`schema_enforcement_failed`, the 5.6 models) | The response is dropped unread and the same request is sent once more, billed like any call. A second failure is an error. |
| Model claims a question is out of scope to dodge citing | `source` is stamped from extraction, not model-reported |
| Model is asked about tournament policy | classifier routes `Tournament`/`OutOfScope` to a decline before any synthesis spend |

### Card names

| Problem | Handling |
|---|---|
| Nicknames ("bob", "goyf") | curated alias table, possessive stripping |
| Old or errata'd names | `printed_names` from every printing |
| Typos | trigram fuzzy with a margin rule |
| Two cards could be meant | `Resolution::Ambiguous` → "did you mean?" buttons, never guessed |
| User wrote both nickname and full name | duplicate-span detection in `core/judge.rs` |
| Rules vocabulary mistaken for a card ("trample") | extraction runs first, so fuzzy sees only card spans |
| Card text has changed since an answer was stored | Oracle fingerprints on each call, and the retirement pass (`db/retire.rs`) |

### Retrieval

| Problem | Handling |
|---|---|
| Right rule uses different words than the question | vector search |
| Vector search returns thematically near but wrong rules | union with the exact sources, and the model can `lookup_rules` |
| Classifier picks the wrong category | full-text and vector search, `lookup_rules` |
| Too much material for the prompt | `Budget` in `bot/synth.rs`, where the structured source survives cuts |
| Model cites a sub-rule shown only inside its parent | the synthesizer hydrates the leaf row so validation finds it |
| CR renumbered, so stored calls cite stale ids | `renumber_map` (ingest, §8) |
| A cited rule was reworded or deleted | retirement pass marks the call retired, and restores it if the text returns |

### Vectors

| Problem | Handling |
|---|---|
| Vectors from two embedding models in one column (silently wrong results) | `embedding_space` table names the model, and readers and writers check it on every use (`db/space.rs`) |
| Embedding model switched while the bot runs | vector search is turned off with an error log rather than mixing spaces |
| Switching models is expensive (re-pays every row) | `ingest reembed --yes` is explicit, probes the new embedder first, and prints a rough cost without `--yes` |
| A switch races an in-flight write | advisory lock: writers take the shared side, the switch takes the exclusive side |
| No embedding key configured | vector search off, and the other sources still work |
| Voyage free-tier token limits | batch size setting `VOYAGE_MAX_BATCH` |
| HNSW post-filtering shrinking results | partial index over the rows that are searched and no others |

### Money and abuse

| Problem | Handling |
|---|---|
| Runaway API spend | `Metered` spend cap by reservation (§9), the only `ChatModel` there is |
| Many concurrent requests | a semaphore (`JUDGE_CONCURRENCY`) shared by web and MCP |
| Anonymous web abuse | per-IP fixed-window rate limit, bucketed on an address the caller cannot forge |
| Leaked MCP token | separate per-window limit on `judge` runs through `/mcp` |
| Agent sessions reading Discord history | `AgentThread` ids are a type that can only be `agent:<uuid>` |
| Oversized agent inputs | bounded question, span, id and answer lengths |

### Operations

| Problem | Handling |
|---|---|
| New CR release | daily scrape of Wizards' page, version compared before download |
| Scryfall data drift | daily bulk re-sync, with content-hashed ruling keys that keep identity |
| Prompt or schema drift breaking the wire format | golden request fixtures pinned byte-for-byte, and the system prompt SHA pinned |
| Losing the database (re-embedding costs money) | weekly `pg_dump` to an S3-compatible bucket with a restore drill |
| Unknown config keys silently ignored | `deny_unknown_fields` and "this option would be ignored" errors at load |

---

## 8. Feedback and stale answers

Stored answers are an asset (examples for future questions) and a liability (they go
stale). Two mechanisms keep them current without a human curator, and a third hands the
rest to one.

**Retirement.** Every call's citations name the text it depends on. The refresh's
retirement pass re-runs the same substring check that admitted each citation, against
today's rules, rulings, Oracle text and format legality. If any check fails, the call is retired and leaves
the prior-call query. If the text comes back, the call is restored. Each call also stores
a fingerprint of the Oracle text of every card in its context, so an erratum retires calls
*about* a card even when they cited only the CR. This replaced an earlier rule that
retired every call on every CR release. That rule threw away many still-correct answers
and kept wrong ones after an erratum.

**Renumbering.** When Wizards inserts a keyword at `702.20`, every later rule shifts by one.
Their bodies change too, because the cross-references inside them shift as well, so
comparing the raw text fails on the release it is meant to handle. Instead, the CR
loader:

1. masks every rule id out of every rule's text,
2. matches old and new rules on the masked text, only where that text is unique on both
   sides,
3. rewrites each old rule with the full old-to-new map, and keeps only matches that then
   reproduce the new rule exactly.

Step 3 rejects a cross-reference that was pointed at a different rule rather than
renumbered. Matched calls get their citation ids, quoted ids and answer text rewritten in
one pass. Anything ambiguous is left for the retirement pass to judge. As in card
resolution, the loader does not guess.

**The feedback queue.** Some wrong answers are not stale, just wrong: the card was
misread, the right rule never retrieved. An *Incorrect* rating opens a form where the
rater can say why, and a *Correct* one offers the same form for what the answer left
out. Each comment becomes an item in a queue the operator works from the admin page,
`judge-cli` or an agent's MCP tools, beside the call's full material. The fix lands in
the data (a card note, a nickname) or the code (retrieval, a prompt), and the item is
resolved with a note saying what was done. A rater who replaces their comment reopens
it.

**Tags.** A queue of free text needs sorting, and some of it is not feedback. Each
comment is sent to a small model (the `[models.tag]` stage, `claude-haiku-5-5` by
default on Anthropic's API) with the question, the answer and the rating. The model
returns one or more tags from a fixed list: `correction`, `additional_context`,
`bad_citation`, `wrong_card`, `misread_question`, `wrong_refusal`, `outdated`, `spam`,
`harassment`, `junk` or `other`.

- The comment is untrusted text, so the call is closed on both sides. The three texts
  are quoted in the user turn where they cannot open a section of the prompt, and the
  output schema accepts only tags from the list. A comment written to steer the model
  can at worst get a wrong tag.
- Tags sort the queue and nothing else. They never change a rating's score, and the
  model that answers questions never sees a comment or a tag.
- The rating is stored before the model is called. A comment waits as *pending* until
  it is tagged, and a pending comment is not shown on the public pages.
- A comment tagged `spam`, `harassment` or `junk` is never shown publicly. One tagged
  nothing but those three is left out of the queue's default view, and whether such
  comments are deleted, which of the three, and after how many days is the operator's
  setting (`JUDGE_FEEDBACK_DELETE`, 30 days by default). The rating itself stays unless
  the operator says otherwise. A comment that is also tagged something else, such as a
  correction that insults someone, is feedback: it is listed and never deleted.
- The spend is bounded beyond the cap. Nothing is sent while less than $0.50 of the cap
  is left, a rewritten comment is sent at most once in ten minutes, a rater has at most
  20 sends an hour, and the whole instance 120.
- The operator can tag a comment by hand, and those tags replace the model's.
- `JUDGE_FEEDBACK_TAGGING=false` turns the model off.

---

## 9. Spend cap

Every model call in every binary goes through one `Metered` wrapper around the backend.
The wrappers in a process share one `SpendMeter` with a cap (`JUDGE_MAX_USD`, default $5).
Before a request is sent, its **worst-case** cost is reserved against the counter: the
request at the input price plus `max_tokens` at the output price. If that would breach the
cap, the request is refused. After the response, the reservation is replaced with the
actual usage. So concurrent callers cannot collectively overshoot, and a response body that
fails to decode is still billed when its usage could be read.

The trait the pipeline calls (`ChatModel`) is sealed and `Metered` is its only implementor,
so a backend that skips the cap cannot be handed to the pipeline. A local model priced
`Free` is counted but never refused.

The call that tags a rater's comment bills to the same meter, through the same wrapper.
At the cap it is refused like any other, and the comment waits untagged until there is
budget.

Embeddings bill to the same meter. The embedder the retriever, the call store and the
ingest steps take (`WithSpace`) is sealed too, implemented only by `MeteredEmbedder`. It
reserves a text's bytes plus a small allowance as tokens, since no tokenizer makes a
token of less than a byte, and settles to the provider's reported usage. A refused
embedding costs a question its vector search, never its answer.

Two prompt-caching details cut cost. The system prompts are stable and carry a cache
breakpoint, so repeated questions reuse the cached prefix. The rendered material in the
synthesis user turn has its own breakpoint, so the tool-round continuation rereads it at
the cache price. After a tool round the `tool_choice` stays `auto` rather than switching to
`none`, because changing it would invalidate that cache.

A full run of the 31-question gold evaluation set costs about $2.30. Development is done
against a mocked HTTP server (`wiremock`), not the live API.

---

## 10. The three interfaces

All three share one composition root, `judge_bot::build_deps`, so they run the same
pipeline.

- **Discord** (`crates/bot`): a `/judge` slash command, thread history as context, "did you
  mean?" buttons answered from the message they are on, rating buttons, card mana symbols drawn as
  application emoji. The rendering logic is pure and unit-tested. A mana emoji tag is about
  thirty characters and must never be cut in half by Discord's length limit, so rendered
  text is carried as segments where only plain text is cuttable.
- **Web** (`crates/api` + `web/`, a SolidJS web app): anonymous, so its ratings never
  reach retrieval; a comment given with one goes to the operator's queue. It also serves
  the public feed of answered questions and a dashboard of their counts. Ambiguity comes
  back as data. The client re-asks with pins that the server rewrites to
  `[[Full Card Name]]`. Session history keys on a client UUID. Rate-limited per IP.
- **Agent** (`crates/agent`, `judge-cli` and `judge-mcp`): the judge as a tool for other AI
  agents. It has two modes. The `judge` tool runs the pipeline as above with the built-in
  model. A **session** runs it in pull mode, where the outside agent *is* the model. It
  receives the extraction prompt, returns extraction JSON, receives the rendered synthesis
  prompt, and returns a verdict. That verdict goes through the same validation. State lives
  in Postgres between calls as a `Stage` enum, with the same one-tool-round, one-retry
  limits. This is also the cheapest way to reproduce a bad answer: Claude Code drives it
  directly (`.claude/skills/judge/SKILL.md`), spending nothing.

---

## 11. Providers

Which chat model and which embedder to use is a `judge.toml` file, not code. The pipeline
talks to a provider-neutral `ChatRequest`/`ChatResponse` in `crates/llm`. `crates/anthropic`
and `crates/openai` are backends that own their wire formats. Anthropic can be reached
directly, through a proxy, or on AWS and GCP with the platform's own credential chains. Any
OpenAI-compatible chat-completions server works, which covers local models. Embeddings come
from Voyage or any OpenAI-compatible `/embeddings` endpoint.

Where a backend cannot enforce the output schema server-side, the adapter appends the schema
to the user turn. The system prompt is therefore byte-identical on every backend, and a
pinned digest and golden fixtures guard that. Every model on a paid provider must have a
price so the cap can reserve for it. Unknown Anthropic models fall back to a table that errs
high.

---

## 12. Evaluation

`eval/gold.yaml` holds 31 questions: 23 adversarially verified, two a human correction of
a reported wrong answer, two about unreleased cards (D42), two about format legality
(D44) and two about printed stats and colors (D51). Each lists the rule ids a correct answer must cite (decisive) and background rule
ids it may leave out (supporting), plus equivalent ids that state the same fact. The two
legality questions list the legality entries to cite instead. Two gates:

- `judge-eval recall` runs card resolution and retrieval, taking the extraction from the
  gold file instead of a model call. It fails below 90% of expected rule ids (decisive
  and supporting) in context, or below 75% in the part the budget shows. It makes no
  chat-model calls.
- `judge-eval answer` runs the full pipeline and scores citation recall on the decisive
  ids, reporting the supporting ids that were cited as well. Each row also records why
  the first attempt was rejected, when the retry ran, and how many stub citations were
  dropped. Runs are stored and can be re-scored for free after the gold set is edited.

Citation recall cannot tell a right answer from a wrong one that cites the right rules.
`judge-eval grade` is a third measure, a score rather than a gate: a model reads each
stored answer with its quotes and the reference, and says whether the ruling follows from
the quotes, whether it agrees with the reference, and which remarks are wrong
(`docs/DECISIONS.md` D28).

The gold set is extended whenever capability is added. It is the closest thing the system
has to a regression suite for the probabilistic parts.

---

## 13. Technology choices

**Rust.** Chosen for what the compiler enforces (`docs/DECISIONS.md` D1 lists nine
invariants, D2 the languages it was weighed against). In this codebase that means:

- Exhaustive enums: every consumer of `Resolution`, `Citation` and `JudgeError` handles
  every case, so "ambiguous" cannot be silently treated as "resolved".
- Newtypes with validators (`nutype`): a `RuleId` matches the CR's id pattern, a rating is
  Correct or Incorrect, a `NonEmpty<Face>` list cannot be empty. Invalid data is
  unconstructible.
- Typestates: `Verdict<Validated>` and `Synth<Final>` make "unvalidated answer reaches
  Discord" and "second tool round" compile errors.
- `Result` everywhere and lints that deny `unwrap`, `expect`, `panic` and slice indexing, so
  every failure on the judge path is a value the Discord layer must render.
- Compile-time checked SQL (`sqlx`): every query is checked against the schema at build
  time, including pgvector columns, so a renamed column is a build failure.
- A crate graph as an effect fence: `crates/core` has no I/O dependencies, so pure logic
  (resolution rules, context assembly, validation) cannot make a network call.

The cost accepted: the HTTP clients for the model APIs are hand-written and pinned against
golden request fixtures.

**Postgres 16 + pgvector + pg_trgm.** One database does relational storage, full-text
search, trigram fuzzy matching and vector search, all joinable in one query with
transactions and advisory locks across them. At this scale a separate vector database would
add an operational component and a consistency problem for nothing. HNSW indexes make
approximate nearest neighbour search fast on a few thousand rows.

**Voyage AI embeddings** (`voyage-3.5`, 1024 dimensions, by default). A query/document
distinction and a hosted API, so the zero-config setup does not need a local model (which
is not worth the trouble under WSL2). Swappable by config.

**Anthropic Claude for both model stages.** Opus 5.6 at medium effort for both: a short
call for extraction and a call with tool use and structured outputs for synthesis. On the
gold set it found every card and every answer agreed with the reference. Low did as well
at the same cost, and cited slightly fewer of the deciding rules. A model
without a measurement extracts at low and synthesizes at high. Prompt caching
matters for the large synthesis turn. This is a default that `judge.toml` can change
(§11).

**axum** for HTTP, **rmcp** for MCP, **SolidJS + Vite** for the web app: conventional,
well-maintained choices for their niches. Discord has no library: the bot uses a small
part of its API (one gateway intent, three events, a dozen REST calls), so it writes those
itself (D43).

**Docker Compose on one host.** A CI-built image run as one `judgebot` service whose
roles are launch options (D25), reached through a bundled Caddy: on the host's loopback
by default, at a public HTTPS name with a Let's Encrypt certificate under the `public`
profile, or through a Cloudflare Tunnel with no open inbound port (D41). It has a
daily data refresh that the running process schedules in the database rather than a
host cron job (D24), weekly backups to any S3-compatible store from an opt-in container
that keeps its schedule in the bucket (D26). `docs/DEPLOYMENT.md` is the runbook.

---

## 14. Glossary

- **RAG (retrieval-augmented generation)**: fetch relevant documents first, then have a
  model answer from them rather than from memory.
- **Embedding**: a fixed-length vector of floats that an embedding model produces from
  text, such that similar meanings give nearby vectors.
- **Vector space / embedding space**: the set of vectors one specific model produces.
  Vectors from different models, or the same model at a different width, are not
  comparable. This bot records which space the database holds.
- **Cosine similarity / distance**: how aligned two vectors are. pgvector's `<=>` is the
  distance (0 is identical).
- **HNSW**: a graph index for approximate nearest-neighbour search. It is fast and
  occasionally misses the true nearest.
- **Dimensions**: the length of the vector (1024 here). More is not automatically better,
  because it costs storage and index time.
- **Full-text search / tsvector / BM25**: keyword search with stemming and rarity
  weighting. BM25 is the relevance score, computed over Postgres's `tsvector` stems.
- **Trigram (pg_trgm)**: similarity based on shared three-character windows. Good for
  typos in names.
- **Hybrid retrieval**: combining keyword, semantic and structured search because each
  fails differently.
- **Structured output**: the model API enforces a JSON schema on the reply.
- **Tool use / function calling**: the model asks the program to run a named function
  (`lookup_rules`) and gets the result back before answering.
- **Prompt caching**: the provider caches a stable prefix of the prompt and charges much
  less to reread it.
- **Typestate**: encoding an object's lifecycle stage in its type so that the wrong
  operation at the wrong stage does not compile.
- **Oracle text**: a Magic card's current official wording, as opposed to what is printed.
- **CR**: the Comprehensive Rules. **MTR / IPG**: tournament policy documents, out of scope.

## 15. Next

- The pipeline: `crates/core/src/judge.rs`, then `verdict.rs` and `quote.rs`.
- Retrieval SQL: `crates/bot/src/db/retrieve.rs` and `rules.rs`.
- The resolution order: `crates/bot/src/db/resolve.rs` (its module comment is thorough).
- Vector-space bookkeeping: `crates/bot/src/db/space.rs`, `crates/embed/src/space.rs`.
- The model contract: `crates/bot/src/prompts/synth_system.md`, and
  `extract_system.md` beside it for the extraction stage.
- The spend cap: `crates/llm/src/spend.rs`.
- The reference and the reasoning: `docs/ARCHITECTURE.md`, `docs/DECISIONS.md`,
  `docs/PROVIDERS.md`.
- Outside reading: the pgvector README (HNSW, distance operators), the Postgres full-text
  search chapter, Voyage AI's docs on `input_type`, and Anthropic's docs on structured
  outputs, tool use and prompt caching.
