//! Integration tests against a throwaway database created from `DATABASE_URL`
//! (`#[sqlx::test]` applies `./migrations` to it). `DATABASE_URL` is read via
//! dotenvy, so the workspace `.env` is enough.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use judge_core::{
    AnswerableSource, Asker, CallStore, Category, CategoryGuess, Confidence, Extraction,
    HistoryScope, InputKind, JudgeError, MatchedVia, Origin, Qa, Question, Resolution, Resolver,
    Retriever, RuleId, Score, Source, Verdict, Visibility,
};
use judge_embed::{
    EmbedBackend, EmbedError, EmbedPrice, EmbedUsage, Embedded, MeteredEmbedder, Provider, Space,
    WithSpace,
};
use judge_llm::SpendMeter;
use pgvector::Vector;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    PgCallStore, PgResolver, PgRetriever, Vectors, retire_unsupported,
    space::{VECTOR_TABLES, column_width, record_space, stored_counts, stored_space, switch_space},
};

/// A Discord rater with user id `id`.
fn rater(id: u64, judge: bool) -> judge_core::Rater {
    judge_core::Rater::Discord {
        user: std::num::NonZeroU64::new(id).unwrap_or(std::num::NonZeroU64::MIN),
        judge,
    }
}

/// A rating of `score`, an Incorrect with the comment "wrong card".
fn rating(score: Score) -> judge_core::Rating {
    let comment = match score {
        Score::Correct => None,
        Score::Incorrect => judge_core::FeedbackText::try_new("wrong card").ok(),
    };
    judge_core::Rating::new(score, comment)
}

const BOB: Uuid = Uuid::from_u128(1);
const URZA_MINE: Uuid = Uuid::from_u128(2);
const URZA_TOWER: Uuid = Uuid::from_u128(3);
const URZA_PLANT: Uuid = Uuid::from_u128(4);
const BONECRUSHER: Uuid = Uuid::from_u128(5);
const BALLISTA: Uuid = Uuid::from_u128(6);
const BOLT: Uuid = Uuid::from_u128(7);
const EMERITUS: Uuid = Uuid::from_u128(8);
const LEOTAU: Uuid = Uuid::from_u128(9);
const RAGAVAN: Uuid = Uuid::from_u128(10);
const RASHMI: Uuid = Uuid::from_u128(11);
const BRUNA_FADING: Uuid = Uuid::from_u128(12);
const BRUNA_ALABASTER: Uuid = Uuid::from_u128(13);
const DOVIN: Uuid = Uuid::from_u128(14);
const AUGUSTIN: Uuid = Uuid::from_u128(15);

/// `(face_idx, face name, oracle text)`.
type FaceSeed = (i16, &'static str, &'static str);

/// One fixture for every sqlx test; its length is the data, not logic.
#[expect(
    clippy::too_many_lines,
    reason = "test fixture: one row per seeded card"
)]
pub(crate) async fn seed(pool: &PgPool) -> anyhow::Result<()> {
    let cards: [(Uuid, &str, &str, &[FaceSeed]); 15] = [
        (
            BOB,
            "Dark Confidant",
            "normal",
            &[(
                0,
                "Dark Confidant",
                "At the beginning of your upkeep, reveal the top card of your library and put that card into your hand. You lose life equal to its mana value.",
            )],
        ),
        (
            URZA_MINE,
            "Urza's Mine",
            "normal",
            &[(0, "Urza's Mine", "{T}: Add {C}.")],
        ),
        (
            URZA_TOWER,
            "Urza's Tower",
            "normal",
            &[(0, "Urza's Tower", "{T}: Add {C}.")],
        ),
        (
            URZA_PLANT,
            "Urza's Power Plant",
            "normal",
            &[(0, "Urza's Power Plant", "{T}: Add {C}.")],
        ),
        (
            BONECRUSHER,
            "Bonecrusher Giant // Stomp",
            "adventure",
            &[
                (
                    0,
                    "Bonecrusher Giant",
                    "Whenever this creature becomes the target of a spell, it deals 2 damage to that spell's controller.",
                ),
                (
                    1,
                    "Stomp",
                    "Damage can't be prevented this turn. Stomp deals 2 damage to any target.",
                ),
            ],
        ),
        (
            BALLISTA,
            "Walking Ballista",
            "normal",
            &[(
                0,
                "Walking Ballista",
                "This creature enters with X +1/+1 counters on it.",
            )],
        ),
        (
            BOLT,
            "Lightning Bolt",
            "normal",
            &[(
                0,
                "Lightning Bolt",
                "Lightning Bolt deals 3 damage to any target.",
            )],
        ),
        (
            EMERITUS,
            "Emeritus of Conflict // Lightning Bolt",
            "prepare",
            &[
                (0, "Emeritus of Conflict", "Prepare {1}{R}"),
                (
                    1,
                    "Lightning Bolt",
                    "Lightning Bolt deals 3 damage to any target.",
                ),
            ],
        ),
        (
            LEOTAU,
            "Grizzled Leotau",
            "normal",
            &[(0, "Grizzled Leotau", "")],
        ),
        (
            RAGAVAN,
            "Ragavan, Nimble Pilferer",
            "normal",
            &[(0, "Ragavan, Nimble Pilferer", "Dash {R}")],
        ),
        (
            RASHMI,
            "Rashmi and Ragavan",
            "normal",
            &[(0, "Rashmi and Ragavan", "")],
        ),
        (
            BRUNA_FADING,
            "Bruna, the Fading Light",
            "normal",
            &[(0, "Bruna, the Fading Light", "")],
        ),
        (
            BRUNA_ALABASTER,
            "Bruna, Light of Alabaster",
            "normal",
            &[(0, "Bruna, Light of Alabaster", "")],
        ),
        (
            DOVIN,
            "Dovin, Grand Arbiter",
            "normal",
            &[(0, "Dovin, Grand Arbiter", "")],
        ),
        (
            AUGUSTIN,
            "Grand Arbiter Augustin IV",
            "normal",
            &[(0, "Grand Arbiter Augustin IV", "")],
        ),
    ];
    for (id, name, layout, faces) in cards {
        sqlx::query("INSERT INTO cards (oracle_id, name, layout) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(name)
            .bind(layout)
            .execute(pool)
            .await?;
        for &(idx, face, text) in faces {
            sqlx::query("INSERT INTO card_faces (oracle_id, face_idx, name, oracle_text) VALUES ($1, $2, $3, $4)")
                .bind(id).bind(idx).bind(face).bind(text).execute(pool).await?;
        }
        sqlx::query("INSERT INTO printed_names (printed_name, oracle_id) VALUES ($1, $2)")
            .bind(name)
            .bind(id)
            .execute(pool)
            .await?;
        for &(_, face, _) in faces {
            sqlx::query("INSERT INTO printed_names (printed_name, oracle_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(face).bind(id).execute(pool).await?;
        }
    }
    // One old printed name shared by two cards: an exact match with no full-name winner.
    for id in [URZA_MINE, URZA_TOWER] {
        sqlx::query("INSERT INTO printed_names (printed_name, oracle_id) VALUES ('Urza Land', $1)")
            .bind(id)
            .execute(pool)
            .await?;
    }
    sqlx::query("INSERT INTO card_aliases (alias, oracle_id) VALUES ('bob', $1)")
        .bind(BOB)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO printed_names (printed_name, oracle_id) VALUES ('Urzas Mine (old)', $1)",
    )
    .bind(URZA_MINE)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO card_notes (oracle_id, note) VALUES ($1, 'Stomp is an Adventure: see 715.')",
    )
    .bind(BONECRUSHER)
    .execute(pool)
    .await?;
    for text in [
        "Stomp can target a player.",
        "The creature ability triggers on any spell.",
    ] {
        sqlx::query("INSERT INTO rulings (oracle_id, key, published_at, text) VALUES ($1, $2, '2019-10-04', $3)")
            .bind(BONECRUSHER)
            .bind(judge_core::ruling_key("2019-10-04", text).to_string())
            .bind(text)
            .execute(pool)
            .await?;
    }

    let rules: [(&str, Option<&str>, &str, &str, &str); 8] = [
        (
            "613",
            None,
            "613",
            "Interaction of Continuous Effects",
            "Section header.",
        ),
        (
            "613.1",
            None,
            "613",
            "",
            "The values of an object's characteristics are determined by starting with the actual object. 613.1d Layer 4: Type-changing effects are applied.",
        ),
        (
            "613.1d",
            Some("613.1"),
            "613",
            "",
            "Layer 4: Type-changing effects are applied. This includes effects that change an object's card type, subtype, and/or supertype.",
        ),
        (
            "613.2",
            None,
            "613",
            "",
            "Within layers 1-6, apply effects from characteristic-defining abilities first.",
        ),
        (
            "614.1",
            None,
            "614",
            "",
            "Some continuous effects are replacement effects.",
        ),
        (
            "702.19",
            None,
            "702",
            "Trample",
            "702.19a Trample is a static ability. 702.19b The controller of an attacking creature with trample first assigns the combat damage to the creature(s) blocking it. Once all those blocking creatures are assigned lethal damage, any remaining damage is assigned as its controller chooses.",
        ),
        (
            "702.2",
            None,
            "702",
            "Deathtouch",
            "702.2b Any nonzero amount of combat damage assigned by a source with deathtouch to a creature is considered to be lethal damage.",
        ),
        (
            "903.4",
            None,
            "903",
            "",
            "The Commander variant uses color identity to determine what cards can be in a deck.",
        ),
    ];
    for (id, parent, subsection, heading, body) in rules {
        sqlx::query("INSERT INTO rules (id, parent_id, subsection, heading, body, examples, cr_version) VALUES ($1, $2, $3, $4, $5, '{}', '20260819')")
            .bind(id).bind(parent).bind(subsection).bind(heading).bind(body).execute(pool).await?;
    }
    sqlx::query("INSERT INTO glossary (term, text, cr_version) VALUES ('Damage', 'Damage is dealt to objects and players.', '20260819'), ('Target', 'A chosen object or player.', '20260819'), ('Deathtouch', 'A keyword ability.', '20260819')")
        .execute(pool).await?;
    sqlx::query("INSERT INTO categories (id, label, subsections) VALUES ('layers', 'Layers', '{613}'), ('replacement_effects', 'Replacement effects', '{614,615,616}'), ('damage_and_life', 'Damage', '{119,120,702.15,702.2}')")
        .execute(pool).await?;
    Ok(())
}

fn resolved_name(r: &Resolution) -> Option<(&str, MatchedVia)> {
    match r {
        Resolution::Resolved { card, via } => Some((card.name.as_str(), *via)),
        _ => None,
    }
}

/// The migration that introduced `rulings.key` backfilled it with a SQL
/// expression; every later row is written by the ingest loader from
/// `judge_core::ruling_key`. The two must agree or a citation stored before the
/// migration points at nothing. Non-ASCII text exercises the UTF-8 encoding step.
#[sqlx::test(migrations = "./migrations")]
async fn ruling_key_sql_backfill_matches_rust(pool: PgPool) -> anyhow::Result<()> {
    for (date, text) in [
        ("2019-10-04", "Stomp can target a player."),
        (
            "2004-10-04",
            "If Humility’s effect is applied — “all creatures lose all abilities” — layer 6 governs.",
        ),
        ("2020-01-01", ""),
    ] {
        let sql: String = sqlx::query_scalar(
            "SELECT left(encode(sha256(convert_to(to_char($1::date, 'YYYY-MM-DD') || E'\\n' || $2, 'UTF8')), 'hex'), 16)",
        )
        .bind(date)
        .bind(text)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            sql,
            judge_core::ruling_key(date, text).to_string(),
            "{date} {text:?}"
        );
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn alias_hit(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let r = PgResolver::new(pool).resolve("Bob").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Dark Confidant", MatchedVia::Alias))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn bracket_hit_on_card_and_face_names(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    let r = resolver.resolve("[[dark confidant]]").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Dark Confidant", MatchedVia::Bracket))
    );
    let r = resolver.resolve("[[Stomp]]").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Bonecrusher Giant // Stomp", MatchedVia::Bracket))
    );
    if let Resolution::Resolved { card, .. } = &r {
        assert_eq!(card.faces.len(), 2);
        assert_eq!(card.faces.last().name, "Stomp");
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn printed_and_exact_steps(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool.clone());
    let r = resolver.resolve("urzas mine (OLD)").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Urza's Mine", MatchedVia::PrintedName))
    );
    // The current name reports `Exact` even though it is also a printed name.
    let r = resolver.resolve("walking ballista").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Walking Ballista", MatchedVia::Exact))
    );
    sqlx::query("DELETE FROM printed_names")
        .execute(&pool)
        .await?;
    let r = resolver.resolve("walking ballista").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Walking Ballista", MatchedVia::Exact))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn full_name_beats_face_name_and_shared_names_stay_ambiguous(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    // "Lightning Bolt" is a card and a face of "Emeritus of Conflict // Lightning Bolt".
    let r = resolver.resolve("lightning bolt").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Lightning Bolt", MatchedVia::Exact))
    );
    let r = resolver.resolve("[[Lightning Bolt]]").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Lightning Bolt", MatchedVia::Bracket))
    );
    let r = resolver.resolve("Emeritus of Conflict").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Emeritus of Conflict // Lightning Bolt", MatchedVia::Exact))
    );
    // Two cards share the old printed name and neither's full name is the span.
    match resolver.resolve("urza land").await? {
        Resolution::Ambiguous { candidates, .. } => assert_eq!(candidates.len(), 2),
        other => anyhow::bail!("expected Ambiguous, got {other:?}"),
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn fuzzy_ignores_a_span_buried_inside_a_word(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    // strict_word_similarity: "led" inside "Grizzled" is not a word match.
    assert!(matches!(
        resolver.resolve("led").await?,
        Resolution::NotFound { .. }
    ));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn the_name_after_the_comma_names_the_card(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    // The epithet alone, any case, with or without a leading "the" on either side.
    for span in ["nimble pilferer", "Nimble Pilferer", "the nimble pilferer"] {
        assert_eq!(
            resolved_name(&resolver.resolve(span).await?),
            Some(("Ragavan, Nimble Pilferer", MatchedVia::Epithet)),
            "{span}"
        );
    }
    for span in ["fading light", "the Fading Light"] {
        assert_eq!(
            resolved_name(&resolver.resolve(span).await?),
            Some(("Bruna, the Fading Light", MatchedVia::Epithet)),
            "{span}"
        );
    }
    // Part of an epithet is not one: it goes on to the looser steps.
    assert!(
        !matches!(
            resolved_name(&resolver.resolve("pilferer").await?),
            Some((_, MatchedVia::Epithet))
        ),
        "a single word of the epithet"
    );
    // An epithet that is also part of another card's name is offered with
    // that card, never taken: players mean Augustin by "Grand Arbiter".
    for span in ["grand arbiter", "the Grand Arbiter", "[[Grand Arbiter]]"] {
        match resolver.resolve(span).await? {
            Resolution::Ambiguous {
                candidates, via, ..
            } => {
                assert_eq!(via, MatchedVia::Epithet, "{span}");
                let mut names: Vec<&str> = candidates.iter().map(|c| c.name.as_str()).collect();
                names.sort_unstable();
                assert_eq!(
                    names,
                    ["Dovin, Grand Arbiter", "Grand Arbiter Augustin IV"],
                    "{span}"
                );
            }
            other => anyhow::bail!("{span}: expected an offer, got {other:?}"),
        }
    }
    // The full name still resolves on its own.
    assert_eq!(
        resolved_name(&resolver.resolve("grand arbiter augustin iv").await?),
        Some(("Grand Arbiter Augustin IV", MatchedVia::Exact))
    );
    // A bracketed epithet is offered, not resolved.
    match resolver.resolve("[[Nimble Pilferer]]").await? {
        Resolution::Ambiguous {
            candidates, via, ..
        } => {
            assert_eq!(via, MatchedVia::Epithet);
            assert!(
                candidates
                    .iter()
                    .any(|c| c.name == "Ragavan, Nimble Pilferer")
            );
        }
        other => anyhow::bail!("expected an offer, got {other:?}"),
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn short_name_before_the_comma_beats_fuzzy(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    // strict_word_similarity ties "Ragavan, Nimble Pilferer" with "Rashmi and Ragavan";
    // only the former is *named* Ragavan.
    let r = resolver.resolve("ragavan").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Ragavan, Nimble Pilferer", MatchedVia::ShortName))
    );
    // Two cards share the short name: still a "did you mean…?".
    match resolver.resolve("Bruna").await? {
        Resolution::Ambiguous {
            candidates, via, ..
        } => {
            assert_eq!(candidates.len(), 2);
            assert_eq!(via, MatchedVia::ShortName);
            assert!(candidates.iter().all(|c| c.name.starts_with("Bruna, ")));
        }
        other => anyhow::bail!("expected Ambiguous, got {other:?}"),
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn fuzzy_ambiguous_for_urza(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let r = PgResolver::new(pool).resolve("urza").await?;
    match r {
        Resolution::Ambiguous {
            query,
            candidates,
            via,
        } => {
            assert_eq!(query, "urza");
            assert_eq!(via, MatchedVia::Fuzzy);
            assert!((2..=5).contains(&candidates.len()), "{candidates:?}");
            assert!(candidates.iter().all(|c| c.name.starts_with("Urza's")));
        }
        other => anyhow::bail!("expected Ambiguous, got {other:?}"),
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn fuzzy_resolves_a_typo(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let r = PgResolver::new(pool).resolve("walking balista").await?;
    assert_eq!(
        resolved_name(&r),
        Some(("Walking Ballista", MatchedVia::Fuzzy))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn not_found_for_gibberish(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool);
    assert!(
        matches!(resolver.resolve("xqzvv plorth").await?, Resolution::NotFound { query } if query == "xqzvv plorth")
    );
    assert!(matches!(
        resolver.resolve("  ").await?,
        Resolution::NotFound { .. }
    ));
    Ok(())
}

fn extraction(categories: &[Category], concepts: &[&str]) -> Extraction {
    let guess = |c: &Category| CategoryGuess {
        category: *c,
        confidence: Confidence::High,
    };
    let (primary, secondary) = categories.split_first().map_or_else(
        || (guess(&Category::Other), vec![]),
        |(p, rest)| (guess(p), rest.iter().map(guess).collect()),
    );
    Extraction {
        card_spans: vec![],
        concepts: concepts.iter().map(|s| (*s).to_owned()).collect(),
        primary,
        secondary,
        source: Source::Cr,
    }
}

/// A validatable answer: long enough, citing the first line of the first rule chunk in `ctx`.
fn cite_first_rule(ctx: &judge_core::Context) -> anyhow::Result<Vec<judge_core::Citation>> {
    let rule = ctx
        .rules
        .first()
        .ok_or_else(|| anyhow::anyhow!("context has no rules to cite"))?;
    let quote = rule
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    anyhow::ensure!(!quote.is_empty(), "first rule has an empty first line");
    Ok(vec![judge_core::Citation::Rule {
        id: rule.id.clone(),
        quote: judge_core::Quote::try_new(quote)?,
    }])
}

fn question(text: &str) -> Question {
    Question {
        thread_id: "t1".into(),
        text: text.into(),
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn retrieve_unions_category_map_and_full_text(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let resolver = PgResolver::new(pool.clone());
    let Resolution::Resolved { card, .. } = resolver.resolve("[[Stomp]]").await? else {
        anyhow::bail!("no card")
    };
    let retriever = PgRetriever::new(pool);
    let ctx = retriever
        .retrieve(
            &question("does trample need lethal damage?"),
            &[card],
            &extraction(&[Category::Layers], &["trample lethal damage"]),
            &judge_core::Tally::new(),
        )
        .await?;
    let ids: Vec<&str> = ctx
        .rules
        .iter()
        .map(|r| -> &str { r.id.as_ref() })
        .collect();
    // The layers rules share no word with a trample question, so they follow the full-text hits;
    // rule-level rows only (no "613" section row, no "613.1d" leaf), in id order.
    assert_eq!(ids, ["702.19", "702.2", "613.1", "613.2"]);
    assert!(!ids.contains(&"613") && !ids.contains(&"613.1d"), "{ids:?}");
    // Full-text search finds trample by phrase and ranks it above deathtouch.
    let trample = ids.iter().position(|id| *id == "702.19");
    let deathtouch = ids.iter().position(|id| *id == "702.2");
    assert!(trample.is_some() && trample < deathtouch, "{ids:?}");
    assert!(!ids.contains(&"903.4"), "{ids:?}");
    assert_eq!(
        ctx.cr_version().map(|v| -> &str { v.as_ref() }),
        Some("20260819")
    );

    assert_eq!(ctx.rulings.len(), 2);
    assert_eq!(
        ctx.rulings.first().map(|r| r.published_at.as_str()),
        Some("2019-10-04")
    );
    let terms: Vec<&str> = ctx.glossary.iter().map(|g| g.term.as_str()).collect();
    assert_eq!(terms, ["Damage", "Target"]);
    assert_eq!(ctx.notes.len(), 1);
    assert!(ctx.prior.is_empty());
    Ok(())
}

/// The rules a card's note names lead `Context.rules`, a leaf as its rule;
/// one the CR does not hold is left out.
#[sqlx::test(migrations = "./migrations")]
async fn retrieve_puts_the_rules_a_note_names_first(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    sqlx::query("UPDATE card_notes SET note = 'Not 999.1. See 903.4 and 613.1d (613.1).'")
        .execute(&pool)
        .await?;
    let resolver = PgResolver::new(pool.clone());
    let Resolution::Resolved { card, .. } = resolver.resolve("[[Stomp]]").await? else {
        anyhow::bail!("no card")
    };
    let ctx = PgRetriever::new(pool)
        .retrieve(
            &question("does trample need lethal damage?"),
            &[card],
            &extraction(&[Category::DamageAndLife], &["trample lethal damage"]),
            &judge_core::Tally::new(),
        )
        .await?;
    let ids: Vec<&str> = ctx.rules.iter().map(|r| r.id.as_ref()).collect();
    assert_eq!(ids.get(..2), Some(&["903.4", "613.1"][..]), "{ids:?}");
    assert_eq!(ids.iter().filter(|id| **id == "613.1").count(), 1);
    assert!(ids.contains(&"702.19"), "{ids:?}");
    Ok(())
}

/// A word few rules hold outweighs one that most hold, however often the
/// common one is repeated.
#[sqlx::test(migrations = "./migrations")]
async fn a_rare_word_outranks_a_common_one(pool: PgPool) -> anyhow::Result<()> {
    for (id, body) in [
        ("100.1", "creature creature creature creature"),
        ("100.2", "creature player"),
        ("100.3", "creature spell"),
        ("100.4", "creature land"),
        ("100.5", "instead of the event"),
    ] {
        sqlx::query("INSERT INTO rules (id, subsection, body, cr_version) VALUES ($1, '100', $2, '20260819')")
            .bind(id).bind(body).execute(&pool).await?;
    }
    let ctx = PgRetriever::new(pool)
        .retrieve(
            &question("does the creature die instead?"),
            &[],
            &extraction(&[Category::Other], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let ids: Vec<&str> = ctx.rules.iter().map(|r| r.id.as_ref()).collect();
    assert_eq!(ids, ["100.5", "100.1", "100.2", "100.3", "100.4"]);
    Ok(())
}

/// The synthesis prompt shows a prefix of `Context.rules`, so the order is
/// what the model reads: the primary category ranked by relevance to the
/// question (not by id), then the full-text hits, then the secondary
/// categories.
#[sqlx::test(migrations = "./migrations")]
async fn retrieve_orders_primary_by_relevance_then_full_text_then_secondary(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    let ctx = PgRetriever::new(pool)
        .retrieve(
            &question("with trample, which abilities apply first within layers?"),
            &[],
            &extraction(
                &[Category::Layers, Category::ReplacementEffects],
                &["apply first"],
            ),
            &judge_core::Tally::new(),
        )
        .await?;
    let ids: Vec<&str> = ctx
        .rules
        .iter()
        .map(|r| -> &str { r.id.as_ref() })
        .collect();
    let at = |id: &str| {
        ids.iter()
            .position(|x| *x == id)
            .ok_or_else(|| anyhow::anyhow!("{id} missing from {ids:?}"))
    };
    // 613.2 matches more of the question ("layers", "apply", "abilities", "first") than 613.1
    // does, so it ranks first despite the higher id.
    assert!(at("613.2")? < at("613.1")?, "{ids:?}");
    // A full-text hit outside every category ranks above the secondary category.
    assert!(at("613.1")? < at("702.19")?, "{ids:?}");
    assert!(at("702.19")? < at("614.1")?, "{ids:?}");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn lookup_rules_expands_subsections(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool);
    let ids = |s: &[&str]| -> Result<Vec<RuleId>, JudgeError> {
        s.iter()
            .map(|id| {
                RuleId::try_new((*id).to_owned())
                    .map_err(anyhow::Error::from)
                    .map_err(JudgeError::from)
            })
            .collect()
    };
    let chunks = retriever.lookup_rules(&ids(&["613", "702.19"])?).await?;
    let got: Vec<&str> = chunks.iter().map(|c| -> &str { c.id.as_ref() }).collect();
    assert_eq!(got, ["613.1", "613.2", "702.19"]);
    // A leaf id returns the leaf and its enclosing rule.
    let chunks = retriever.lookup_rules(&ids(&["613.1d"])?).await?;
    let got: Vec<&str> = chunks.iter().map(|c| -> &str { c.id.as_ref() }).collect();
    assert_eq!(got, ["613.1", "613.1d"]);
    assert_eq!(
        chunks
            .last()
            .and_then(|c| c.parent_id.as_ref())
            .map(|p| -> &str { p.as_ref() }),
        Some("613.1")
    );
    assert!(retriever.lookup_rules(&[]).await?.is_empty());
    Ok(())
}

/// A call is stored with its origin, and a private one, rated well, is still
/// never a prior-call example.
#[sqlx::test(migrations = "./migrations")]
async fn a_private_call_is_stored_with_its_asker_and_never_a_prior_call(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply, before colour and abilities.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let origin = Origin::Discord {
        asker: Asker::new(std::num::NonZeroU64::MIN.saturating_add(41), "urza"),
        visibility: Visibility::Private,
    };
    let call = store
        .persist(&q, &origin, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    store
        .rate(call, &rater(1, true), &rating(Score::Correct))
        .await?;
    let row: (String, Option<String>, Option<String>, bool) =
        sqlx::query_as("SELECT interface, asker_id, asker_name, private FROM calls WHERE id = $1")
            .bind(call.into_inner())
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        row,
        (
            "discord".to_owned(),
            Some("42".to_owned()),
            Some("urza".to_owned()),
            true
        )
    );
    let after = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(after.prior.is_empty(), "{:?}", after.prior);
    for (interface, origin) in [
        ("web", Origin::Web),
        ("mcp", Origin::Mcp(Visibility::Public)),
        ("cli", Origin::Cli(Visibility::Private)),
    ] {
        let id = store
            .persist(&q, &origin, &verdict, &ctx, &judge_core::Tally::new())
            .await?;
        let (stored, private, asker): (String, bool, Option<String>) =
            sqlx::query_as("SELECT interface, private, asker_id FROM calls WHERE id = $1")
                .bind(id.into_inner())
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            (stored.as_str(), private, asker),
            (interface, origin.is_private(), None)
        );
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn persist_then_prior_calls_and_rate_upserts(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply, before colour and abilities.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;

    let ctx2 = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert_eq!(ctx2.prior.len(), 1);
    let prior = ctx2
        .prior
        .first()
        .ok_or_else(|| anyhow::anyhow!("no prior"))?;
    assert_eq!(prior.id, call);
    assert_eq!(prior.rating_count, 0);
    assert!((prior.rating - 2.0).abs() < 1e-6);
    // Other categories do not see it.
    let other = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Combat], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(other.prior.is_empty());
    // A question about a card the call did not involve does not see it either.
    let Resolution::Resolved { card: bob, .. } =
        PgResolver::new(pool.clone()).resolve("bob").await?
    else {
        anyhow::bail!("no bob")
    };
    let unrelated = retriever
        .retrieve(
            &q,
            std::slice::from_ref(&bob),
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(unrelated.prior.is_empty());
    let ctx_bob = retriever
        .retrieve(
            &q,
            std::slice::from_ref(&bob),
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let v2 = Verdict::new(
        "Bob's trigger resolves and you lose life equal to the card's mana value.".into(),
        Confidence::High,
        cite_first_rule(&ctx_bob)?,
        Category::Layers,
    )
    .validate(&ctx_bob, AnswerableSource::Cr)?;
    let call_bob = store
        .persist(&q, &Origin::Web, &v2, &ctx_bob, &judge_core::Tally::new())
        .await?;
    let with_bob = retriever
        .retrieve(
            &q,
            std::slice::from_ref(&bob),
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert_eq!(
        with_bob.prior.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![call_bob]
    );
    sqlx::query("DELETE FROM calls WHERE id = $1")
        .bind(call_bob.into_inner())
        .execute(&pool)
        .await?;

    let layers = || extraction(&[Category::Layers], &[]);
    let priors = |ctx: &judge_core::Context| ctx.prior.iter().map(|p| p.id).collect::<Vec<_>>();

    // rate() upserts on (call_id, user_id).
    store
        .rate(call, &rater(1, false), &rating(Score::Incorrect))
        .await?;
    store
        .rate(call, &rater(1, true), &rating(Score::Correct))
        .await?;
    let (n, score, judge): (i64, i16, bool) = sqlx::query_as(
        "SELECT count(*), min(score), bool_or(is_judge) FROM ratings WHERE call_id = $1",
    )
    .bind(call.into_inner())
    .fetch_one(&pool)
    .await?;
    assert_eq!((n, score, judge), (1, 3, true));
    let ctx3 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    let prior = ctx3
        .prior
        .first()
        .ok_or_else(|| anyhow::anyhow!("no prior"))?;
    assert_eq!(prior.rating_count, 1);
    // One crowd 3 would smooth to 2.25; the judge's score stands as given.
    assert!(
        (prior.rating - 3.0).abs() < 1e-6,
        "judge score overrides: {}",
        prior.rating
    );

    // A judge's Incorrect excludes the call on its own, whatever the count.
    store
        .rate(call, &rater(1, true), &rating(Score::Incorrect))
        .await?;
    let ctx4 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    assert!(priors(&ctx4).is_empty(), "a judge's lone Incorrect");
    // ... and against a crowd that rated it Correct.
    for u in [2, 3, 4, 5] {
        store
            .rate(call, &rater(u, false), &rating(Score::Correct))
            .await?;
    }
    let ctx5 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    assert!(
        priors(&ctx5).is_empty(),
        "a judge's Incorrect over the crowd"
    );
    // A judge's Correct brings it back.
    store
        .rate(call, &rater(1, true), &rating(Score::Correct))
        .await?;
    let ctx6 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    assert_eq!(priors(&ctx6), vec![call]);

    // With no judge rating, the crowd needs five votes to exclude: four 1s
    // smooth to 1.43 and keep the call, a fifth (1.375) drops it.
    sqlx::query("DELETE FROM ratings WHERE call_id = $1 AND is_judge")
        .bind(call.into_inner())
        .execute(&pool)
        .await?;
    for u in [2, 3, 4, 5] {
        store
            .rate(call, &rater(u, false), &rating(Score::Incorrect))
            .await?;
    }
    let ctx7 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    assert_eq!(priors(&ctx7), vec![call], "four crowd votes do not exclude");
    store
        .rate(call, &rater(6, false), &rating(Score::Incorrect))
        .await?;
    let ctx8 = retriever
        .retrieve(&q, &[], &layers(), &judge_core::Tally::new())
        .await?;
    assert!(priors(&ctx8).is_empty(), "five crowd votes of 1 exclude");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn history_returns_the_last_n_oldest_first(pool: PgPool) -> anyhow::Result<()> {
    let store = PgCallStore::new(pool.clone());
    assert!(
        store
            .history("t1", 5, HistoryScope::Public)
            .await?
            .is_empty()
    );
    // Explicit timestamps: `now()` is per statement here, but ordering must not
    // depend on how fast the inserts run.
    for (q, a, secs) in [("q1", "a1", 0.0_f64), ("q2", "a2", 1.0), ("q3", "a3", 2.0)] {
        sqlx::query(
            "INSERT INTO calls (thread_id, interface, question, answer, category, source, cr_version, created_at) \
             VALUES ('t1', 'discord', $1, $2, 'layers', 'cr', '20260819', timestamptz '2026-08-29 12:00:00+00' + make_interval(secs => $3))",
        )
        .bind(q)
        .bind(a)
        .bind(secs)
        .execute(&pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO calls (thread_id, interface, question, answer, category, source, cr_version) \
         VALUES ('t2', 'discord', 'elsewhere', 'x', 'layers', 'cr', '20260819')",
    )
    .execute(&pool)
    .await?;
    let qa = |q: &str, a: &str| Qa {
        question: q.into(),
        answer: a.into(),
    };
    assert_eq!(
        store.history("t1", 2, HistoryScope::Public).await?,
        vec![qa("q2", "a2"), qa("q3", "a3")]
    );
    assert_eq!(
        store.history("t1", 10, HistoryScope::Public).await?,
        vec![qa("q1", "a1"), qa("q2", "a2"), qa("q3", "a3")]
    );
    assert!(
        store
            .history("t1", 0, HistoryScope::Public)
            .await?
            .is_empty()
    );
    assert_eq!(
        store.history("t2", 5, HistoryScope::Public).await?,
        vec![qa("elsewhere", "x")]
    );
    assert!(
        store
            .history("nope", 5, HistoryScope::Public)
            .await?
            .is_empty()
    );
    Ok(())
}

/// A private call is never another question's history in its thread; a
/// private agent question reads its own thread whole.
#[sqlx::test(migrations = "./migrations")]
async fn history_leaves_private_calls_out_unless_asked_to(pool: PgPool) -> anyhow::Result<()> {
    let store = PgCallStore::new(pool.clone());
    for (q, private, secs) in [("public", false, 0.0_f64), ("private", true, 1.0)] {
        sqlx::query(
            "INSERT INTO calls (thread_id, interface, private, question, answer, category, source, cr_version, created_at) \
             VALUES ('agent:t', 'mcp', $1, $2, 'a', 'layers', 'cr', '20260819', timestamptz '2026-08-29 12:00:00+00' + make_interval(secs => $3))",
        )
        .bind(private)
        .bind(q)
        .bind(secs)
        .execute(&pool)
        .await?;
    }
    let questions = |h: Vec<Qa>| h.into_iter().map(|qa| qa.question).collect::<Vec<_>>();
    assert_eq!(
        questions(store.history("agent:t", 5, HistoryScope::Public).await?),
        ["public"]
    );
    assert_eq!(
        questions(
            store
                .history("agent:t", 5, HistoryScope::WithPrivate)
                .await?
        ),
        ["public", "private"]
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn possessive_nickname_hits_the_alias_step(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let r = PgResolver::new(pool).resolve("bob's").await?;
    match r {
        Resolution::Resolved { card, via } => {
            assert_eq!(card.name, "Dark Confidant");
            assert_eq!(via, MatchedVia::Alias);
        }
        other => anyhow::bail!("expected Resolved, got {other:?}"),
    }
    Ok(())
}

/// `(retired?, retired_reason)` of one call.
async fn retirement_state(
    pool: &PgPool,
    id: judge_core::CallId,
) -> anyhow::Result<(bool, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT retired_at IS NOT NULL, retired_reason FROM calls WHERE id = $1")
            .bind(id.into_inner())
            .fetch_one(pool)
            .await?,
    )
}

/// Retirement is a function of the data: a call is live exactly while every
/// citation it was admitted with would be admitted today, and comes back when
/// the cited text does.
#[sqlx::test(migrations = "./migrations")]
async fn retirement_follows_citation_validity_both_ways(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let cites = cite_first_rule(&ctx)?;
    let rule_id = match cites.first() {
        Some(judge_core::Citation::Rule { id, .. }) => id.as_ref().to_owned(),
        other => anyhow::bail!("expected a rule citation, got {other:?}"),
    };
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply, before colour and abilities.".into(),
        Confidence::High,
        cites,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    let prior_visible = || async {
        let c = retriever
            .retrieve(
                &q,
                &[],
                &extraction(&[Category::Layers], &[]),
                &judge_core::Tally::new(),
            )
            .await?;
        anyhow::Ok(c.prior.iter().any(|p| p.id == call))
    };

    // Nothing changed: nothing retired.
    let s = retire_unsupported(&pool).await?;
    assert_eq!(
        (s.checked, s.retired, s.restored, s.still_retired),
        (1, 0, 0, 0)
    );
    assert!(prior_visible().await?);

    // The cited rule is reworded so the quote no longer appears: retired, with
    // the offending citation named, and gone from retrieval.
    let (original,): (String,) = sqlx::query_as("SELECT body FROM rules WHERE id = $1")
        .bind(&rule_id)
        .fetch_one(&pool)
        .await?;
    sqlx::query("UPDATE rules SET body = 'Rewritten in a later release.' WHERE id = $1")
        .bind(&rule_id)
        .execute(&pool)
        .await?;
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.retired, s.restored, s.still_retired), (1, 0, 0));
    let (retired, reason) = retirement_state(&pool, call).await?;
    assert!(retired);
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.starts_with(&format!("unsupported citation: rule {rule_id}:"))),
        "{reason:?}"
    );
    assert!(!prior_visible().await?);

    // A second pass changes nothing but confirms the state.
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.retired, s.restored, s.still_retired), (0, 0, 1));

    // The text is restored: the call comes back.
    sqlx::query("UPDATE rules SET body = $2 WHERE id = $1")
        .bind(&rule_id)
        .bind(&original)
        .execute(&pool)
        .await?;
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.retired, s.restored, s.still_retired), (0, 1, 0));
    assert_eq!(retirement_state(&pool, call).await?, (false, None));
    assert!(prior_visible().await?);

    // A citation that no longer decodes (a pre-migration ruling citation that
    // could not be mapped) retires the call rather than counting as nothing cited.
    sqlx::query(r#"UPDATE calls SET citations = '[{"kind":"scryfall_ruling","card":"00000000-0000-0000-0000-000000000001","idx":0,"quote":"x"}]' WHERE id = $1"#)
        .bind(call.into_inner())
        .execute(&pool)
        .await?;
    let s = retire_unsupported(&pool).await?;
    assert_eq!(s.retired, 1);
    let (retired, reason) = retirement_state(&pool, call).await?;
    assert!(
        retired
            && reason
                .as_deref()
                .is_some_and(|r| r.starts_with("stored citations do not decode")),
        "{reason:?}"
    );

    // The CR version no longer gates retrieval on its own: a live call from an
    // older release is still an example.
    sqlx::query("UPDATE calls SET citations = '[]', retired_at = NULL, retired_reason = NULL, cr_version = '20250101' WHERE id = $1")
        .bind(call.into_inner())
        .execute(&pool)
        .await?;
    assert!(
        prior_visible().await?,
        "retrieval filters on retired_at, not cr_version"
    );
    Ok(())
}

/// The two cases the citation check alone would miss or mishandle: a ruling
/// that disappears and comes back keeps its identity (content key), and a
/// card whose Oracle text changes retires a call that only cited the CR.
/// A reply is stored under the call it replies to, one deeper; its chain is
/// read back oldest first; it is never rated or embedded; it is live only
/// while the call it replies to is; and it goes when that call does.
#[sqlx::test(migrations = "./migrations")]
async fn a_reply_is_stored_under_its_call_and_lives_and_dies_with_it(
    pool: PgPool,
) -> anyhow::Result<()> {
    use judge_core::{Preceding, Rated, RatedNew, ReplyDepth, ReplyRefused};
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let layers = || extraction(&[Category::Layers], &[]);
    let tally = judge_core::Tally::new;
    let q = question("how do layers work?");
    let ctx = retriever.retrieve(&q, &[], &layers(), &tally()).await?;
    let cites = cite_first_rule(&ctx)?;
    let rule_id = match cites.first() {
        Some(judge_core::Citation::Rule { id, .. }) => id.as_ref().to_owned(),
        other => anyhow::bail!("expected a rule citation, got {other:?}"),
    };
    let answer = "Layer 4 is where type-changing effects apply, before colour and abilities.";
    let root = Verdict::new(
        answer.into(),
        Confidence::High,
        cites.clone(),
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    assert_eq!(root.in_reply_to(), None);
    let root_id = store
        .persist(&q, &Origin::Web, &root, &ctx, &tally())
        .await?;

    // Nothing to reply to, and nothing for an instance that has replies off.
    assert!(
        store
            .chain(judge_core::CallId::new(Uuid::from_u128(77)))
            .await?
            .is_none()
    );
    let off = crate::reply::admit(&store, ReplyDepth::OFF, root_id, &Origin::Web, "t1").await;
    assert!(
        matches!(
            off,
            Err(crate::reply::NotAdmitted::Refused(ReplyRefused::Off))
        ),
        "{off:?}"
    );
    let three = ReplyDepth::parse(Some("3")).map_err(|e| anyhow::anyhow!(e.0))?;

    // One reply, judged from the chain: it cites what the chain already
    // shows, keeps none of it, and is stored at depth 2.
    let reply_to = |call| crate::reply::admit(&store, three, call, &Origin::Web, "elsewhere");
    let reply = |text: &'static str, to: judge_core::ReplyTo| {
        let (retriever, store, cites) = (&retriever, &store, cites.clone());
        async move {
            let rq = Question {
                thread_id: "elsewhere".into(),
                text: text.into(),
            };
            let mut rctx = retriever.retrieve(&rq, &[], &layers(), &tally()).await?;
            judge_core::continue_chain(&mut rctx, &to, retriever).await?;
            let v = Verdict::new(
                "Yes: that is still what the layer rule quoted above says.".into(),
                Confidence::High,
                cites,
                Category::Layers,
            )
            .validate(&rctx, AnswerableSource::Cr)?;
            let id = store
                .persist(&rq, &Origin::Web, &v, &rctx, &tally())
                .await?;
            anyhow::Ok((id, v))
        }
    };
    let to = reply_to(root_id).await?;
    assert_eq!(to.parent(), root_id);
    assert_eq!(to.citations().cloned().collect::<Vec<_>>(), cites);
    assert!(
        matches!(Preceding::Reply(to.clone()).history().as_ref(), [qa] if qa.question == q.text)
    );
    let (first, v) = reply("so type changes come before colour?", to).await?;
    assert!(v.citations().is_empty());
    assert_eq!(
        v.in_reply_to().map(|r| (r.to, r.depth.get())),
        Some((root_id, 2))
    );
    let row = |id: judge_core::CallId| {
        let pool = &pool;
        async move {
            let r: (Option<Uuid>, i16, bool) = sqlx::query_as(
                "SELECT reply_to, depth, embedding IS NULL FROM calls WHERE id = $1",
            )
            .bind(id.into_inner())
            .fetch_one(pool)
            .await?;
            anyhow::Ok(r)
        }
    };
    assert_eq!(row(first).await?, (Some(root_id.into_inner()), 2, true));
    assert_eq!(row(root_id).await?.0, None);

    // A reply to the reply: the chain is read oldest first, and is then full.
    let to = reply_to(first).await?;
    let asked: Vec<&str> = to.turns().map(|t| t.question.as_str()).collect();
    assert_eq!(
        asked,
        ["how do layers work?", "so type changes come before colour?"]
    );
    assert_eq!(to.depth().get(), 3);
    let (second, _) = reply("and abilities after that?", to).await?;
    assert_eq!(row(second).await?, (Some(first.into_inner()), 3, true));
    let full = reply_to(second).await;
    assert!(
        matches!(
            full,
            Err(crate::reply::NotAdmitted::Refused(
                ReplyRefused::TooDeep { .. }
            ))
        ),
        "{full:?}"
    );

    // A reply is never rated: to a rater it is a call that is not there.
    assert_eq!(
        store
            .rate(first, &rater(1, false), &rating(Score::Correct))
            .await?,
        Rated::CallGone
    );
    assert_eq!(
        store
            .rate_if_new(first, &rater(1, false), &rating(Score::Correct))
            .await?,
        RatedNew::CallGone
    );
    let (ratings,): (i64,) = sqlx::query_as("SELECT count(*) FROM ratings")
        .fetch_one(&pool)
        .await?;
    assert_eq!(ratings, 0);
    assert_eq!(
        store
            .rate(root_id, &rater(1, false), &rating(Score::Correct))
            .await?,
        Rated::Recorded
    );

    // A reply that cites nothing is not retired for that.
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.checked, s.retired), (3, 0));
    // The question's rule is reworded: its replies go with it, and come back with it.
    let (original,): (String,) = sqlx::query_as("SELECT body FROM rules WHERE id = $1")
        .bind(&rule_id)
        .fetch_one(&pool)
        .await?;
    sqlx::query("UPDATE rules SET body = 'Rewritten in a later release.' WHERE id = $1")
        .bind(&rule_id)
        .execute(&pool)
        .await?;
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.retired, s.restored, s.still_retired), (3, 0, 0));
    for id in [first, second] {
        assert_eq!(
            retirement_state(&pool, id).await?,
            (
                true,
                Some("an earlier answer it rests on was retired".to_owned())
            )
        );
    }
    // What the chain cited no longer holds, so a new reply inherits nothing
    // and keeps what it cites itself: today's text. It is judged on that,
    // and stays live under a retired question it may well be correcting.
    let to = reply_to(root_id).await?;
    let rq = question("still true?");
    let mut rctx = retriever.retrieve(&rq, &[], &layers(), &tally()).await?;
    judge_core::continue_chain(&mut rctx, &to, &retriever).await?;
    assert!(rctx.inherited().is_empty());
    let corrected = Verdict::new(
        "No longer: the rule was rewritten, and this is what it says now.".into(),
        Confidence::High,
        vec![judge_core::Citation::Rule {
            id: RuleId::try_new(rule_id.clone())?,
            quote: judge_core::Quote::try_new("Rewritten in a later release.")?,
        }],
        Category::Layers,
    )
    .validate(&rctx, AnswerableSource::Cr)?;
    assert_eq!(corrected.citations().len(), 1);
    let correction = store
        .persist(&rq, &Origin::Web, &corrected, &rctx, &tally())
        .await?;
    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.checked, s.retired, s.still_retired), (4, 0, 3));
    assert_eq!(retirement_state(&pool, correction).await?, (false, None));
    sqlx::query("UPDATE rules SET body = $2 WHERE id = $1")
        .bind(&rule_id)
        .bind(&original)
        .execute(&pool)
        .await?;
    let s = retire_unsupported(&pool).await?;
    // The question and its two replies come back; the correction's own
    // citation no longer holds, so now it is the one retired.
    assert_eq!((s.retired, s.restored, s.still_retired), (1, 3, 0));
    sqlx::query("DELETE FROM calls WHERE id = $1")
        .bind(correction.into_inner())
        .execute(&pool)
        .await?;

    // A private call's chain says so, for `admit` to refuse. The store
    // keeps the same rule: a public reply to it is not stored, whatever an
    // interface admitted (here, a chain read while the call was public).
    let stale = reply_to(first).await?;
    sqlx::query("UPDATE calls SET private = true, interface = 'mcp' WHERE id = $1")
        .bind(first.into_inner())
        .execute(&pool)
        .await?;
    let rq = Question {
        thread_id: "elsewhere".into(),
        text: "and in public?".into(),
    };
    let mut rctx = retriever.retrieve(&rq, &[], &layers(), &tally()).await?;
    judge_core::continue_chain(&mut rctx, &stale, &retriever).await?;
    let leak = Verdict::new(
        "Yes: that is still what the layer rule quoted above says.".into(),
        Confidence::High,
        cites.clone(),
        Category::Layers,
    )
    .validate(&rctx, AnswerableSource::Cr)?;
    assert!(
        store
            .persist(&rq, &Origin::Web, &leak, &rctx, &tally())
            .await
            .is_err(),
        "a public reply under a private call is refused by the store"
    );
    // Private, in the call's own thread, it is stored.
    let own = Question {
        thread_id: "elsewhere".into(),
        text: "and in private?".into(),
    };
    let private = Origin::Mcp(Visibility::Private);
    let kept = store
        .persist(&own, &private, &leak, &rctx, &tally())
        .await?;
    assert_eq!(row(kept).await?.1, 3);
    let other_thread = Question {
        thread_id: "another".into(),
        text: "and from another thread?".into(),
    };
    assert!(
        store
            .persist(&other_thread, &private, &leak, &rctx, &tally())
            .await
            .is_err()
    );
    let hidden = crate::reply::admit(
        &store,
        ReplyDepth::parse(Some("9")).map_err(|e| anyhow::anyhow!(e.0))?,
        first,
        &Origin::Web,
        "elsewhere",
    )
    .await;
    assert!(
        matches!(
            hidden,
            Err(crate::reply::NotAdmitted::Refused(ReplyRefused::NotFound))
        ),
        "{hidden:?}"
    );

    // Deleting the question deletes its replies.
    sqlx::query("DELETE FROM calls WHERE id = $1")
        .bind(root_id.into_inner())
        .execute(&pool)
        .await?;
    let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM calls")
        .fetch_one(&pool)
        .await?;
    assert_eq!(left, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn retirement_sees_rulings_and_context_card_text(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let bonecrusher = judge_core::CardId::new(BONECRUSHER);
    let q = question("can Stomp target a player?");
    let card = super::cards::load_cards(&pool, &[BONECRUSHER]).await?;
    let ctx = retriever
        .retrieve(
            &q,
            &card,
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let ruling = ctx
        .rulings
        .iter()
        .find(|r| r.card == bonecrusher && r.text.starts_with("Stomp can target"))
        .ok_or_else(|| anyhow::anyhow!("seeded ruling not retrieved"))?
        .clone();
    let mut cites = cite_first_rule(&ctx)?;
    cites.push(judge_core::Citation::ScryfallRuling {
        card: bonecrusher,
        ruling: ruling.key,
        quote: judge_core::Quote::try_new("target a player")?,
    });
    let verdict = Verdict::new(
        "Yes: Stomp can target a player, and the damage cannot be prevented this turn.".into(),
        Confidence::High,
        cites,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    assert_eq!(retire_unsupported(&pool).await?.retired, 0);

    // The ruling is removed (as a refresh does before reinserting): retired, naming it.
    sqlx::query("DELETE FROM rulings WHERE oracle_id = $1 AND key = $2")
        .bind(BONECRUSHER)
        .bind(ruling.key.to_string())
        .execute(&pool)
        .await?;
    assert_eq!(retire_unsupported(&pool).await?.retired, 1);
    let (retired, reason) = retirement_state(&pool, call).await?;
    assert!(
        retired
            && reason
                .as_deref()
                .is_some_and(|r| r.starts_with("unsupported citation: ruling")),
        "{reason:?}"
    );

    // Reinserted with the same date and text — a different position would have
    // broken a positional citation; the content key does not care.
    sqlx::query(
        "INSERT INTO rulings (oracle_id, key, published_at, text) VALUES ($1, $2, $3::date, $4)",
    )
    .bind(BONECRUSHER)
    .bind(ruling.key.to_string())
    .bind(&ruling.published_at)
    .bind(&ruling.text)
    .execute(&pool)
    .await?;
    assert_eq!(retire_unsupported(&pool).await?.restored, 1);

    // An erratum to a context card retires the call even though no citation
    // quotes the card: the answer was about that card as it then read.
    sqlx::query("UPDATE card_faces SET oracle_text = oracle_text || ' Stomp can’t target players.' WHERE oracle_id = $1 AND face_idx = 1")
        .bind(BONECRUSHER)
        .execute(&pool)
        .await?;
    assert_eq!(retire_unsupported(&pool).await?.retired, 1);
    let (retired, reason) = retirement_state(&pool, call).await?;
    assert!(
        retired
            && reason
                .as_deref()
                .is_some_and(|r| r.contains("Oracle text of Bonecrusher Giant")),
        "{reason:?}"
    );

    // A call persisted before fingerprints existed declares no card dependency.
    sqlx::query("UPDATE calls SET context_ids = context_ids - 'card_text' WHERE id = $1")
        .bind(call.into_inner())
        .execute(&pool)
        .await?;
    assert_eq!(retire_unsupported(&pool).await?.restored, 1);
    Ok(())
}

// ---------- the vector space ----------

/// A fixed-vector embedder of a chosen space that counts its calls, behind a
/// meter (free unless a test prices it), as every embedder is.
struct FakeEmbedder {
    space: Space,
    calls: AtomicUsize,
}

impl FakeEmbedder {
    fn new(provider: Provider, model: &str, dimensions: usize) -> Arc<MeteredEmbedder<Self>> {
        Self::billed(
            provider,
            model,
            dimensions,
            &SpendMeter::new(),
            EmbedPrice::Free,
        )
    }

    fn billed(
        provider: Provider,
        model: &str,
        dimensions: usize,
        meter: &SpendMeter,
        price: EmbedPrice,
    ) -> Arc<MeteredEmbedder<Self>> {
        Arc::new(MeteredEmbedder::priced(
            Self {
                space: Space {
                    provider,
                    model: model.to_owned(),
                    dimensions,
                },
                calls: AtomicUsize::new(0),
            },
            meter.clone(),
            price,
        ))
    }
}

/// Requests that reached the fake (the meter refuses before it).
fn calls(fake: &MeteredEmbedder<FakeEmbedder>) -> usize {
    fake.inner().calls.load(Ordering::SeqCst)
}

#[async_trait]
impl EmbedBackend for FakeEmbedder {
    async fn embed(&self, texts: &[&str], _kind: InputKind) -> Result<Embedded, EmbedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Embedded {
            vectors: texts
                .iter()
                .map(|_| vec![0.25; self.space.dimensions])
                .collect(),
            usage: EmbedUsage::Tokens(1),
        })
    }
    fn space(&self) -> &Space {
        &self.space
    }
}

fn voyage() -> Space {
    Space {
        provider: Provider::Voyage,
        model: "voyage-3.5".into(),
        dimensions: 1024,
    }
}

/// The HNSW index definitions the catalogue holds, by index name.
async fn index_definitions(pool: &PgPool) -> anyhow::Result<Vec<(String, String)>> {
    let names: Vec<&str> = VECTOR_TABLES.iter().map(|t| t.index).collect();
    Ok(sqlx::query_as::<_, (String, String)>(
        "SELECT indexname, indexdef FROM pg_indexes WHERE indexname = ANY($1) ORDER BY indexname",
    )
    .bind(&names)
    .fetch_all(pool)
    .await?)
}

#[sqlx::test(migrations = "./migrations")]
async fn vectors_embed_only_into_the_stored_space(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    // No row yet: nothing is embedded, so vector search stays off and the embedder is never called.
    let fake = FakeEmbedder::new(Provider::Voyage, "voyage-3.5", 1024);
    let vectors = Vectors::new(pool.clone(), Arc::clone(&fake) as Arc<dyn WithSpace>);
    assert!(!vectors.enabled().await);
    assert!(
        vectors
            .embed("lifelink", InputKind::Query, &judge_core::Tally::new())
            .await
            .is_none()
    );
    assert_eq!(calls(&fake), 0);
    // The row appears (the first `ingest embed`): the same `Vectors` picks it up without a restart.
    record_space(&pool, &voyage()).await?;
    assert!(vectors.enabled().await);
    assert!(
        vectors
            .embed("lifelink", InputKind::Query, &judge_core::Tally::new())
            .await
            .is_some_and(|v| v.as_slice().len() == 1024)
    );
    assert_eq!(calls(&fake), 1);

    // Another model at the same width: a mismatch, never mixed.
    let other = FakeEmbedder::new(Provider::OpenAi, "nomic-embed-text", 1024);
    let mismatched = Arc::new(Vectors::new(
        pool.clone(),
        Arc::clone(&other) as Arc<dyn WithSpace>,
    ));
    assert!(!mismatched.enabled().await);
    assert!(
        mismatched
            .embed("lifelink", InputKind::Query, &judge_core::Tally::new())
            .await
            .is_none()
    );
    assert!(
        format!("{mismatched:?}").contains("Mismatch"),
        "{mismatched:?}"
    );

    // Through the adapters: retrieval still succeeds (the other sources run), a persisted call
    // carries no vector, and the embedder behind the mismatch is never called.
    let q = question("Does lifelink work on Dark Confidant's trigger?");
    let ctx = PgRetriever::new(pool.clone())
        .with_vectors(Arc::clone(&mismatched))
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &["lifelink"]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(!ctx.rules.is_empty());
    let store = PgCallStore::new(pool.clone()).with_vectors(Arc::clone(&mismatched));
    let v = Verdict::new(
        "Lifelink applies to any damage the creature deals, including from its trigger.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let id = store
        .persist(&q, &Origin::Web, &v, &ctx, &judge_core::Tally::new())
        .await?;
    let embedded: bool =
        sqlx::query_scalar("SELECT embedding IS NOT NULL FROM calls WHERE id = $1")
            .bind(id.into_inner())
            .fetch_one(&pool)
            .await?;
    assert!(
        !embedded,
        "a call is stored without a vector rather than with one of another space"
    );
    assert_eq!(calls(&other), 0);
    assert_eq!(calls(&fake), 1);

    // A `reembed` under a running process: the same `Vectors` that was on turns off on its
    // next use (the row is re-read every time), instead of erroring on the new width.
    let nomic = Space {
        provider: Provider::OpenAi,
        model: "nomic-embed-text".into(),
        dimensions: 768,
    };
    switch_space(&pool, &nomic).await?;
    assert!(!vectors.enabled().await);
    assert!(
        vectors
            .embed("lifelink", InputKind::Query, &judge_core::Tally::new())
            .await
            .is_none()
    );
    assert!(format!("{vectors:?}").contains("Mismatch"), "{vectors:?}");
    assert_eq!(calls(&fake), 1);
    // And the writer's check: under the shared lock the same answer, with a matching
    // embedder allowed to write in that transaction.
    let mut tx = pool.begin().await?;
    assert!(!vectors.hold(&mut tx).await?);
    let matching = FakeEmbedder::new(Provider::OpenAi, "nomic-embed-text", 768);
    let on = Vectors::new(pool.clone(), Arc::clone(&matching) as Arc<dyn WithSpace>);
    assert!(on.hold(&mut tx).await?);
    tx.commit().await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_persisted_call_carries_a_vector_only_of_the_stored_space(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    record_space(&pool, &voyage()).await?;
    let fake = FakeEmbedder::new(Provider::Voyage, "voyage-3.5", 1024);
    let vectors = Arc::new(Vectors::new(
        pool.clone(),
        Arc::clone(&fake) as Arc<dyn WithSpace>,
    ));
    let store = PgCallStore::new(pool.clone()).with_vectors(Arc::clone(&vectors));
    let q = question("Does lifelink work on Dark Confidant's trigger?");
    let ctx = PgRetriever::new(pool.clone())
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &["lifelink"]),
            &judge_core::Tally::new(),
        )
        .await?;
    let v = Verdict::new(
        "Lifelink applies to any damage the creature deals.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let embedded = |id: judge_core::CallId| {
        let pool = pool.clone();
        async move {
            anyhow::Ok(
                sqlx::query_scalar::<_, bool>(
                    "SELECT embedding IS NOT NULL FROM calls WHERE id = $1",
                )
                .bind(id.into_inner())
                .fetch_one(&pool)
                .await?,
            )
        }
    };
    // The stored space is the embedder's: the vector is written.
    let id = store
        .persist(&q, &Origin::Web, &v, &ctx, &judge_core::Tally::new())
        .await?;
    assert!(embedded(id).await?);
    // A reply to it is never a prior-call example, so it is not embedded:
    // no vector, and no request for one.
    let two = judge_core::ReplyDepth::parse(Some("2")).map_err(|e| anyhow::anyhow!(e.0))?;
    let to = crate::reply::admit(&store, two, id, &Origin::Web, "t1").await?;
    let rq = question("Still the same with two of them?");
    let retriever = PgRetriever::new(pool.clone());
    let mut rctx = retriever
        .retrieve(
            &rq,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    judge_core::continue_chain(&mut rctx, &to, &retriever).await?;
    let reply = Verdict::new(
        "Yes: that is still what the layer rule quoted above says.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&rctx, AnswerableSource::Cr)?;
    let before = calls(&fake);
    let reply_id = store
        .persist(&rq, &Origin::Web, &reply, &rctx, &judge_core::Tally::new())
        .await?;
    assert!(!embedded(reply_id).await?);
    assert_eq!(calls(&fake), before, "nothing was sent to the embedder");
    // The database moves to another model of the same width: the next persist, whose
    // embedder still matched a moment ago, stores no vector rather than a Voyage one.
    let nomic = Space {
        provider: Provider::OpenAi,
        model: "nomic-embed-text".into(),
        dimensions: 1024,
    };
    switch_space(&pool, &nomic).await?;
    let id = store
        .persist(
            &question("Another question about lifelink?"),
            &Origin::Web,
            &v,
            &ctx,
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(!embedded(id).await?);
    assert_eq!(
        calls(&fake),
        before,
        "the mismatch is seen before the request goes out"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn at_the_spend_cap_a_question_is_answered_and_stored_without_a_vector(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    record_space(&pool, &voyage()).await?;
    // A cap with nothing left: the query embedding and the call's are both refused unsent.
    let meter = SpendMeter::new().with_max_spend_usd(0.0)?;
    let fake = FakeEmbedder::billed(
        Provider::Voyage,
        "voyage-3.5",
        1024,
        &meter,
        EmbedPrice::Table(0.06),
    );
    let vectors = Arc::new(Vectors::new(
        pool.clone(),
        Arc::clone(&fake) as Arc<dyn WithSpace>,
    ));
    assert!(
        vectors.enabled().await,
        "the space matches: only the cap is in the way"
    );
    let q = question("Does lifelink work on Dark Confidant's trigger?");
    let ctx = PgRetriever::new(pool.clone())
        .with_vectors(Arc::clone(&vectors))
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &["lifelink"]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(!ctx.rules.is_empty(), "the other sources still answer");
    let store = PgCallStore::new(pool.clone()).with_vectors(Arc::clone(&vectors));
    let v = Verdict::new(
        "Lifelink applies to any damage the creature deals.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let id = store
        .persist(&q, &Origin::Web, &v, &ctx, &judge_core::Tally::new())
        .await?;
    let null: bool = sqlx::query_scalar("SELECT embedding IS NULL FROM calls WHERE id = $1")
        .bind(id.into_inner())
        .fetch_one(&pool)
        .await?;
    assert!(null, "stored, with the vector left for `ingest embed`");
    assert_eq!(calls(&fake), 0, "nothing was sent");
    assert_eq!(
        (meter.embedding_refusals(), meter.refusals()),
        (2, 0),
        "not the chat refusals the questions alert watches"
    );
    // Room again (a new period, a raised cap): the next embedding goes through.
    meter.set_max_spend_usd(1.0)?;
    assert!(
        vectors
            .embed("lifelink", InputKind::Query, &judge_core::Tally::new())
            .await
            .is_some()
    );
    assert_eq!(calls(&fake), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn switch_space_retypes_columns_clears_vectors_and_rebuilds_indexes_atomically(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    record_space(&pool, &voyage()).await?;
    sqlx::query("INSERT INTO glossary (term, text, cr_version, embedding) VALUES ('Lifelink', 'A keyword.', '20260819', $1)")
        .bind(Vector::from(vec![0.1; 1024]))
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE rules SET embedding = $1 WHERE parent_id IS NULL")
        .bind(Vector::from(vec![0.1; 1024]))
        .execute(&pool)
        .await?;
    let before = index_definitions(&pool).await?;
    assert_eq!(before.len(), 3, "{before:?}");
    assert!(stored_counts(&pool).await?.iter().any(|(_, n)| *n > 0));

    let nomic = Space {
        provider: Provider::OpenAi,
        model: "nomic-embed-text".into(),
        dimensions: 768,
    };
    switch_space(&pool, &nomic).await?;
    for t in VECTOR_TABLES {
        assert_eq!(column_width(&pool, t.table).await?, 768, "{}", t.table);
    }
    assert!(
        stored_counts(&pool).await?.iter().all(|(_, n)| *n == 0),
        "{:?}",
        stored_counts(&pool).await?
    );
    assert_eq!(stored_space(&pool).await?, Some(nomic.clone()));
    // The indexes are back exactly as the migrations define them: HNSW, cosine, partial on rules.
    let after = index_definitions(&pool).await?;
    assert_eq!(after, before, "index definitions survive the switch");
    let rules_idx = after
        .iter()
        .find(|(n, _)| n == "rules_embedding_idx")
        .map_or_default(|(_, d)| d.clone());
    assert!(
        rules_idx.contains("USING hnsw")
            && rules_idx.contains("vector_cosine_ops")
            && rules_idx.contains("WHERE (parent_id IS NULL)"),
        "{rules_idx}"
    );
    // The new width is what the columns accept now.
    sqlx::query("UPDATE glossary SET embedding = $1")
        .bind(Vector::from(vec![0.2; 768]))
        .execute(&pool)
        .await?;
    assert!(
        sqlx::query("UPDATE glossary SET embedding = $1")
            .bind(Vector::from(vec![0.2; 1024]))
            .execute(&pool)
            .await
            .is_err()
    );
    let held = stored_counts(&pool).await?;
    assert!(
        held.iter().any(|(t, n)| *t == "glossary" && *n > 0),
        "{held:?}"
    );

    // A width pgvector refuses (`vector(N)` allows at most 16000) fails the switch, and
    // nothing of it survives: the width, the vectors and the row are as before.
    let huge = Space {
        provider: Provider::OpenAi,
        model: "huge".into(),
        dimensions: 20_000,
    };
    let err = switch_space(&pool, &huge)
        .await
        .err()
        .map_or_default(|e| format!("{e:#}"));
    assert!(
        err.contains("ALTER TABLE rules ALTER COLUMN embedding TYPE vector(20000)"),
        "{err}"
    );
    for t in VECTOR_TABLES {
        assert_eq!(column_width(&pool, t.table).await?, 768, "{}", t.table);
    }
    assert_eq!(
        stored_counts(&pool).await?,
        held,
        "the vectors cleared inside the failed transaction are back"
    );
    assert_eq!(stored_space(&pool).await?, Some(nomic.clone()));
    assert_eq!(index_definitions(&pool).await?, before);
    // A width the column accepts but HNSW does not (2000 is its limit): the failing step
    // is `CREATE INDEX`, after the columns were retyped, and still nothing survives. This
    // is the bound `config::Dimensions` enforces at load.
    let wide = Space {
        provider: Provider::OpenAi,
        model: "text-embedding-3-large".into(),
        dimensions: 2048,
    };
    let err = switch_space(&pool, &wide)
        .await
        .err()
        .map_or_default(|e| format!("{e:#}"));
    assert!(err.contains("CREATE INDEX rules_embedding_idx"), "{err}");
    assert_eq!(column_width(&pool, "rules").await?, 768);
    assert_eq!(stored_counts(&pool).await?, held);
    assert_eq!(stored_space(&pool).await?, Some(nomic));
    Ok(())
}

/// A call row as `/forget` leaves it: asker id, asker name, question, answer, private.
type ForgottenRow = (Option<String>, Option<String>, String, String, bool);

/// `/forget` deletes exactly the caller's ratings and anonymizes their calls
/// and failed calls: another user's stay, every call stays, and a second call
/// reports nothing left to delete.
#[sqlx::test(migrator = "crate::MIGRATOR")]
async fn forget_user_deletes_only_that_users_ratings_and_anonymizes_their_calls(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    // User 11 asks one public and one private question; user 22 asks one.
    let asked = |id: u64, name: &str, visibility| Origin::Discord {
        asker: Asker::new(
            std::num::NonZeroU64::new(id).unwrap_or(std::num::NonZeroU64::MIN),
            name,
        ),
        visibility,
    };
    let call = store
        .persist(
            &q,
            &asked(11, "urza", Visibility::Public),
            &verdict,
            &ctx,
            &judge_core::Tally::new(),
        )
        .await?;
    store
        .persist(
            &question("my private question"),
            &asked(11, "urza", Visibility::Private),
            &verdict,
            &ctx,
            &judge_core::Tally::new(),
        )
        .await?;
    store
        .persist(
            &question("b's question"),
            &asked(22, "mishra", Visibility::Public),
            &verdict,
            &ctx,
            &judge_core::Tally::new(),
        )
        .await?;
    store
        .rate(call, &rater(11, false), &rating(Score::Correct))
        .await?;
    store
        .rate(call, &rater(22, true), &rating(Score::Incorrect))
        .await?;

    store
        .record_failure(&judge_core::FailedCall {
            origin: asked(11, "urza", Visibility::Private),
            thread_id: "t".into(),
            question: "secret question".into(),
            error: "boom".into(),
            first_rejection: Some("r".into()),
            attempts: vec!["an answer".into()],
        })
        .await?;
    store
        .record_failure(&judge_core::FailedCall {
            origin: asked(22, "mishra", Visibility::Public),
            thread_id: "t".into(),
            question: "b's question".into(),
            error: "boom".into(),
            first_rejection: None,
            attempts: vec![],
        })
        .await?;
    // User 11 also has a comment on a call of their own, in the queue.
    store
        .rate(call, &rater(11, false), &rating(Score::Incorrect))
        .await?;
    let gone = store.forget_user("11").await?;
    assert_eq!(
        (gone.ratings, gone.feedback, gone.calls, gone.failures),
        (1, 1, 2, 1)
    );
    let again = store.forget_user("11").await?;
    assert_eq!(
        (again.ratings, again.feedback, again.calls, again.failures),
        (0, 0, 0, 0),
        "idempotent"
    );
    let items: Vec<String> = sqlx::query_scalar("SELECT user_id FROM feedback_queue")
        .fetch_all(&pool)
        .await?;
    assert_eq!(items, vec!["22".to_owned()], "only user 22's item is left");
    let rows: Vec<(Option<String>, Option<String>, String, bool)> = sqlx::query_as(
        "SELECT asker_id, asker_name, question, private FROM failed_calls ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        rows,
        vec![
            (None, None, "[removed]".to_owned(), true),
            (
                Some("22".to_owned()),
                Some("mishra".to_owned()),
                "b's question".to_owned(),
                false
            )
        ]
    );
    let left: Vec<String> = sqlx::query_scalar("SELECT user_id FROM ratings ORDER BY user_id")
        .fetch_all(&pool)
        .await?;
    assert_eq!(left, vec!["22".to_owned()]);
    // Every call stays. The public one keeps its text, the private one loses
    // it, and neither keeps who asked; the other user's is untouched.
    // Ordered by what the test set, not by created_at: persists can share a
    // microsecond, and a tie broken on the question sorts by the collation.
    let calls: Vec<ForgottenRow> = sqlx::query_as(
        "SELECT asker_id, asker_name, question, answer, private FROM calls \
         ORDER BY asker_id NULLS FIRST, private",
    )
    .fetch_all(&pool)
    .await?;
    let cleared: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE citations = '[]' AND context_ids = '{}'), \
                count(*) FILTER (WHERE citations <> '[]') FROM calls WHERE private",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        cleared,
        (1, 0),
        "a forgotten private call keeps no citations or cards"
    );
    let answer = verdict.answer().to_owned();
    assert_eq!(
        calls,
        vec![
            (
                None,
                None,
                "how do layers work?".to_owned(),
                answer.clone(),
                false
            ),
            (
                None,
                None,
                "[removed]".to_owned(),
                "[removed]".to_owned(),
                true
            ),
            (
                Some("22".to_owned()),
                Some("mishra".to_owned()),
                "b's question".to_owned(),
                answer,
                false
            ),
        ]
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn usage_counts_calls_by_interface_joins_the_ledger_and_lists_the_worst_rated(
    pool: PgPool,
) -> anyhow::Result<()> {
    // Everything happened at noon yesterday (UTC), one date read once: the
    // window ends today by the database's clock, so a test run that crosses
    // midnight still finds it all in one day of the window.
    let yesterday: String =
        sqlx::query_scalar("SELECT ((now() AT TIME ZONE 'utc')::date - 1)::text")
            .fetch_one(&pool)
            .await?;
    let mut ids = Vec::new();
    for (thread, interface, private) in [
        ("123456789", "discord", false),
        ("web:0b0e", "web", false),
        ("agent:77aa", "mcp", true),
        ("987654321", "discord", true),
        ("agent:88bb", "agent", false),
    ] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO calls (thread_id, interface, private, question, answer, category, source, confidence, citations,              context_ids, cr_version, created_at) VALUES ($1, $3, $4, 'does  it\nwork?', 'yes', 'combat', 'cr', 'high',              '[]', '{}', '20260819', ($2::date + time '12:00') AT TIME ZONE 'utc') RETURNING id",
        )
        .bind(thread)
        .bind(&yesterday)
        .bind(interface)
        .bind(private)
        .fetch_one(&pool)
        .await?;
        ids.push(id);
    }
    let first = ids.first().copied().unwrap_or_default();
    sqlx::query("INSERT INTO ratings (call_id, user_id, score, is_judge) VALUES ($1, 'u1', 1, false), ($1, 'u2', 1, false)")
        .bind(first)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO spend_days (day, micro_usd, calls) VALUES          ($1::date, 1250000, 9), ($1::date - 399, 9000000, 1)",
    )
    .bind(&yesterday)
    .execute(&pool)
    .await?;

    let u = crate::db::stats::usage(&pool, &crate::db::stats::OperatorQuery::default()).await?;
    assert_eq!(u.days, 30);
    assert_eq!(u.dashboard.by_day.len(), 30, "every day of the window");
    assert_eq!(
        u.spend_by_day.len(),
        1,
        "the row 400 days back is outside the window"
    );
    let day = u
        .dashboard
        .by_day
        .iter()
        .find(|d| d.day == yesterday)
        .ok_or_else(|| anyhow::anyhow!("no day"))?;
    assert_eq!(
        (
            day.discord,
            day.web,
            day.mcp,
            day.cli,
            day.agent_session,
            day.agent
        ),
        (2, 1, 1, 0, 0, 1)
    );
    assert_eq!(day.private, Some(2));
    assert_eq!(u.private, 2);
    let spent = u
        .spend_by_day
        .first()
        .ok_or_else(|| anyhow::anyhow!("no spend"))?;
    assert_eq!(
        (spent.day.as_str(), spent.llm_calls),
        (yesterday.as_str(), 9)
    );
    assert!((u.usd - 1.25).abs() < 1e-9);
    assert_eq!(u.dashboard.questions, 5);
    assert_eq!(u.dashboard.ratings.discord.incorrect, 2);
    assert_eq!(
        (u.budget.period, u.budget.cap_usd),
        (None, None),
        "no process has recorded its settings: unknown, not this one's"
    );
    assert_eq!(u.retired_calls, 0);
    assert_eq!(u.lowest_rated.len(), 1, "unrated calls are not listed");
    let worst = u
        .lowest_rated
        .first()
        .ok_or_else(|| anyhow::anyhow!("no worst"))?;
    assert_eq!((worst.call, worst.ratings), (first, 2));
    assert_eq!(worst.question, "does it work?");
    assert!(worst.effective_score < 2.0);
    assert!(u.refresh_runs.is_empty(), "no refresh recorded");

    // The latest refresh runs, whatever the window, at most five.
    for days_ago in [400, 3, 2, 1, 0, 0] {
        sqlx::query(
            "INSERT INTO refresh_runs (started_at, finished_at, trigger, process, ok)
             VALUES (now() - make_interval(days => $1), now() - make_interval(days => $1), 'schedule', 'bot', true)",
        )
        .bind(days_ago)
        .execute(&pool)
        .await?;
    }
    let one = crate::db::stats::OperatorQuery {
        span: crate::db::stats::Span {
            days: Some(1),
            ..crate::db::stats::Span::default()
        },
        ..crate::db::stats::OperatorQuery::default()
    };
    let u = crate::db::stats::usage(&pool, &one).await?;
    assert_eq!(
        u.refresh_runs.len(),
        usize::try_from(crate::ingest::runs::RECENT_RUNS)?
    );
    assert_eq!(u.refresh_runs_note, None);

    // A schema without the table: no runs and a note, not an error.
    sqlx::query("DROP TABLE refresh_runs")
        .execute(&pool)
        .await?;
    let u = crate::db::stats::usage(&pool, &one).await?;
    assert!(u.refresh_runs.is_empty());
    assert!(
        u.refresh_runs_note
            .as_deref()
            .is_some_and(|n| n.contains("judgebot ingest migrate")),
        "{:?}",
        u.refresh_runs_note
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_failed_call_is_kept_cut_to_size_and_pruned(pool: PgPool) -> Result<(), JudgeError> {
    let store = PgCallStore::new(pool.clone());
    let failed = |n: usize| judge_core::FailedCall {
        thread_id: format!("t{n}"),
        question: "q".repeat(5_000),
        origin: Origin::Cli(Visibility::from_private(n == 0)),
        error: "empty verdict".to_owned(),
        first_rejection: Some("the answer names 111.10 without citing it".to_owned()),
        attempts: vec!["a".repeat(20_000), String::new()],
    };
    store.record_failure(&failed(0)).await?;
    let row =
        sqlx::query!("SELECT private, char_length(question) AS \"q!\", attempts FROM failed_calls")
            .fetch_one(&pool)
            .await
            .map_err(|e| JudgeError::Upstream(e.into()))?;
    assert!(row.private);
    assert_eq!(row.q, 2_001, "cut to 2000 characters and marked");
    assert_eq!(
        row.attempts
            .iter()
            .map(|a| a.chars().count())
            .collect::<Vec<_>>(),
        [8_001, 0]
    );

    // Rows older than 30 days go on the next insert.
    sqlx::query!("UPDATE failed_calls SET created_at = now() - interval '31 days'")
        .execute(&pool)
        .await
        .map_err(|e| JudgeError::Upstream(e.into()))?;
    store.record_failure(&failed(1)).await?;
    let left = sqlx::query_scalar!("SELECT count(*) AS \"n!\" FROM failed_calls")
        .fetch_one(&pool)
        .await
        .map_err(|e| JudgeError::Upstream(e.into()))?;
    assert_eq!(left, 1);
    Ok(())
}

/// A run is one `judge_runs` row with its charges in billing order, linked to
/// what it left; deleting the call or the failed call keeps the run, unlinked.
#[sqlx::test(migrations = "./migrations")]
async fn a_run_is_recorded_with_its_charges_and_outlives_its_call(
    pool: PgPool,
) -> anyhow::Result<()> {
    use judge_core::{Charge, Cost, Left, Outcome, RunRecord, Stage, Tokens};
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply, before colour and abilities.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    let charge = |stage, tokens: Option<Tokens>, cost| Charge {
        stage,
        provider: "anthropic".into(),
        model: "claude-opus-5-6".into(),
        tokens,
        cost,
    };
    let reported = Some(Tokens {
        input: 10,
        output: 20,
        cache_read: 30,
        cache_write: 40,
    });
    let answered = RunRecord {
        interface: judge_core::Interface::Web,
        private: false,
        outcome: Outcome::Answered,
        elapsed: std::time::Duration::from_millis(1_500),
        retried: true,
        charges: vec![
            charge(Stage::Extraction, reported, Cost::Billed(0.001_234_4)),
            charge(Stage::Synthesis, reported, Cost::Billed(0.25)),
            charge(Stage::ToolRound, None, Cost::WorstCase(0.5)),
        ],
        left: Left::Call(call),
    };
    store.record_run(&answered).await?;
    let failed = store
        .record_failure(&judge_core::FailedCall {
            origin: Origin::Cli(Visibility::Private),
            thread_id: "agent:x".into(),
            question: "q".into(),
            error: "e".into(),
            first_rejection: None,
            attempts: vec![],
        })
        .await?;
    store
        .record_run(&RunRecord {
            interface: judge_core::Interface::Cli,
            private: true,
            outcome: Outcome::AtCap,
            elapsed: std::time::Duration::ZERO,
            retried: false,
            charges: vec![],
            left: Left::Failure(failed),
        })
        .await?;

    let runs = sqlx::query!(
        r#"SELECT interface, private, outcome, retried, tool_round, call_id, failed_call_id,
                  (finished_at - started_at) AS "took!"
           FROM judge_runs ORDER BY private"#
    )
    .fetch_all(&pool)
    .await?;
    let [web, cli] = runs.as_slice() else {
        anyhow::bail!("two runs, got {}", runs.len());
    };
    assert_eq!(
        (
            web.interface.as_str(),
            web.outcome.as_str(),
            web.retried,
            web.tool_round
        ),
        ("web", "answered", true, true)
    );
    assert_eq!(web.call_id, Some(call.into_inner()));
    assert_eq!(web.took.microseconds, 1_500_000);
    assert_eq!(
        (
            cli.interface.as_str(),
            cli.private,
            cli.outcome.as_str(),
            cli.tool_round
        ),
        ("cli", true, "at_cap", false)
    );
    assert_eq!(cli.failed_call_id, Some(failed.0));
    let charges = sqlx::query!(
        "SELECT seq, stage, input_tokens, cache_write_tokens, micro_usd, cost_estimated
         FROM judge_run_charges ORDER BY seq"
    )
    .fetch_all(&pool)
    .await?;
    let got: Vec<_> = charges
        .iter()
        .map(|c| {
            (
                c.seq,
                c.stage.as_str(),
                c.input_tokens,
                c.cache_write_tokens,
                c.micro_usd,
                c.cost_estimated,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (0, "extraction", Some(10), Some(40), 1_234, false),
            (1, "synthesis", Some(10), Some(40), 250_000, false),
            (2, "tool_round", None, None, 500_000, true),
        ]
    );

    // Retention and the failed-call bound delete what a run points at; the run stays.
    sqlx::query!("DELETE FROM calls").execute(&pool).await?;
    sqlx::query!("DELETE FROM failed_calls")
        .execute(&pool)
        .await?;
    let left = sqlx::query!(
        r#"SELECT count(*) AS "runs!", count(call_id) AS "calls!", count(failed_call_id) AS "failures!"
           FROM judge_runs"#
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!((left.runs, left.calls, left.failures), (2, 0, 0));
    Ok(())
}

/// The migration's CHECK lists hold every `Outcome` and every `Stage`, so a
/// new variant cannot ship with a constraint that refuses it.
#[sqlx::test(migrations = "./migrations")]
async fn every_outcome_and_stage_is_storable(pool: PgPool) -> anyhow::Result<()> {
    use judge_core::{Charge, Cost, Left, Outcome, RunRecord, Stage};
    let store = PgCallStore::new(pool.clone());
    for outcome in Outcome::ALL {
        store
            .record_run(&RunRecord {
                interface: judge_core::Interface::Mcp,
                private: false,
                outcome,
                elapsed: std::time::Duration::from_millis(1),
                retried: false,
                charges: Stage::ALL
                    .iter()
                    .map(|&stage| Charge {
                        stage,
                        provider: "openai".into(),
                        model: "local".into(),
                        tokens: None,
                        cost: Cost::ZERO,
                    })
                    .collect(),
                left: Left::Nothing,
            })
            .await?;
    }
    let n = sqlx::query_scalar!(r#"SELECT count(DISTINCT outcome) AS "n!" FROM judge_runs"#)
        .fetch_one(&pool)
        .await?;
    assert_eq!(usize::try_from(n)?, Outcome::ALL.len());
    Ok(())
}

/// The retention deletes calls past it with their ratings and nothing
/// younger; a call that cited a deleted one as a prior call stays live.
#[sqlx::test(migrations = "./migrations")]
async fn prune_deletes_old_calls_and_their_ratings_and_retires_no_citer(
    pool: PgPool,
) -> anyhow::Result<()> {
    use crate::ingest::prune::{self, Days};
    seed(&pool).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work?");
    let ctx = retriever
        .retrieve(
            &q,
            &[],
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let answer = "Layer 4 is where type-changing effects apply, before colour and abilities.";
    let verdict = || {
        Verdict::new(
            answer.into(),
            Confidence::High,
            cite_first_rule(&ctx)?,
            Category::Layers,
        )
        .validate(&ctx, AnswerableSource::Cr)
        .map_err(anyhow::Error::from)
    };
    let tally = judge_core::Tally::new();
    let old = store
        .persist(&q, &Origin::Web, &verdict()?, &ctx, &tally)
        .await?;
    let new = store
        .persist(&q, &Origin::Web, &verdict()?, &ctx, &tally)
        .await?;
    store
        .rate(old, &rater(1, false), &rating(Score::Correct))
        .await?;
    store
        .rate(new, &rater(1, false), &rating(Score::Correct))
        .await?;
    // The newer call also cites the older one as a prior call.
    sqlx::query(
        "UPDATE calls SET citations = citations || jsonb_build_array(jsonb_build_object(
             'kind', 'prior_call', 'id', $2::uuid, 'quote', 'type-changing effects apply'))
         WHERE id = $1",
    )
    .bind(new.into_inner())
    .bind(old.into_inner())
    .execute(&pool)
    .await?;
    retire_unsupported(&pool).await?;
    assert!(!retirement_state(&pool, new).await?.0, "its citations hold");

    sqlx::query("UPDATE calls SET created_at = now() - interval '91 days' WHERE id = $1")
        .bind(old.into_inner())
        .execute(&pool)
        .await?;
    let mut lease = crate::ingest::lease(&pool, "prune-test").await?;
    let days = Days::new(90).ok_or_else(|| anyhow::anyhow!("90 days"))?;
    let pruned = prune::run(&mut lease, days).await?;
    assert_eq!((pruned.days, pruned.calls, pruned.ratings), (90, 1, 1));
    let left: Vec<(uuid::Uuid,)> = sqlx::query_as("SELECT id FROM calls")
        .fetch_all(&pool)
        .await?;
    assert_eq!(left, vec![(new.into_inner(),)]);
    let ratings: i64 = sqlx::query_scalar("SELECT count(*) FROM ratings")
        .fetch_one(&pool)
        .await?;
    assert_eq!(ratings, 1, "the younger call keeps its rating");
    assert_eq!(
        store
            .rate(old, &rater(2, false), &rating(Score::Correct))
            .await?,
        judge_core::Rated::CallGone,
        "a rating of a deleted call says so"
    );
    assert_eq!(
        store
            .rate(new, &rater(2, false), &rating(Score::Correct))
            .await?,
        judge_core::Rated::Recorded
    );
    // Nothing more to delete the second time.
    assert_eq!(prune::run(&mut lease, days).await?.calls, 0);
    lease.release().await;

    let s = retire_unsupported(&pool).await?;
    assert_eq!((s.checked, s.retired), (1, 0));
    assert_eq!(
        retirement_state(&pool, new).await?,
        (false, None),
        "a citation of a deleted call still holds"
    );
    Ok(())
}

/// D42: a card first printed after today is upcoming, covered only while the
/// loaded CR is dated within the window before it and mentions every rules
/// term on it; a released card is never assessed.
#[sqlx::test(migrations = "./migrations")]
async fn upcoming_cards_are_assessed_against_the_loaded_cr(pool: PgPool) -> anyhow::Result<()> {
    use judge_core::{CardStatus, Coverage, Gap, Release};
    seed(&pool).await?;
    sqlx::query("UPDATE rules SET cr_version = to_char(current_date, 'YYYYMMDD')")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE card_faces SET type_line = 'Creature — Human Wizard' WHERE oracle_id = $1")
        .bind(BOB)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO glossary (term, text, cr_version) \
         VALUES ('Creature', 'A card type. See Human and Wizard; also typecycling.', '20260819')",
    )
    .execute(&pool)
    .await?;
    let at = |days: i32, keywords: &'static [&'static str]| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE cards SET first_printed = current_date + $2, keywords = $3 WHERE oracle_id = $1",
            )
            .bind(BOB)
            .bind(days)
            .bind(keywords)
            .execute(&pool)
            .await?;
            let cards = super::cards::load_cards(&pool, &[BOB]).await?;
            anyhow::Ok(cards.into_iter().next().map(|c| c.release))
        }
    };
    let status = |r: &Option<Release>| r.as_ref().map(Release::status);

    assert_eq!(at(0, &[]).await?, Some(Release::Released), "out today");
    assert_eq!(status(&at(7, &[]).await?), Some(CardStatus::Previewed));
    // A family member counts as mentioned through its family's word.
    assert_eq!(
        status(&at(7, &["Wizardcycling"]).await?),
        Some(CardStatus::Previewed)
    );
    let unknown = at(7, &["Face a dilemma"]).await?;
    assert_eq!(
        unknown,
        Some(Release::assess(
            Some(upcoming_date(&pool, 7).await?),
            false,
            vec!["Face a dilemma".into()]
        ))
    );
    let far = at(60, &[]).await?;
    assert!(
        matches!(
            &far,
            Some(Release::Upcoming(u))
                if matches!(&u.coverage, Coverage::Uncovered { gaps }
                    if gaps.iter().all(|g| *g == Gap::CrPredatesSet))
        ),
        "{far:?}"
    );
    // The retirement pass's loader never assesses.
    let text = super::cards::load_card_text(&pool, &[BOB]).await?;
    assert_eq!(text.first().map(|c| &c.release), Some(&Release::Released));
    Ok(())
}

async fn upcoming_date(pool: &PgPool, days: i32) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT to_char(current_date + $1, 'YYYY-MM-DD')")
            .bind(days)
            .fetch_one(pool)
            .await?,
    )
}

/// D42: a call whose reply noted an unreleased card stores which, and a call
/// about a card that was not out when it was answered is never an example,
/// whether the note was stored or the card's date says so.
#[sqlx::test(migrations = "./migrations")]
async fn calls_about_unreleased_cards_are_never_examples(pool: PgPool) -> anyhow::Result<()> {
    seed(&pool).await?;
    sqlx::query("UPDATE cards SET first_printed = current_date + 60 WHERE oracle_id = $1")
        .bind(BOB)
        .execute(&pool)
        .await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let q = question("how do layers work with bob?");
    let cards = super::cards::load_cards(&pool, &[BOB]).await?;
    let ctx = retriever
        .retrieve(
            &q,
            &cards,
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let verdict = Verdict::new(
        "Layer 4 is where type-changing effects apply, before colour and abilities.".into(),
        Confidence::High,
        cite_first_rule(&ctx)?,
        Category::Layers,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    assert!(verdict.cards().iter().all(|c| c.status.noted()));
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    let stored: Vec<Uuid> = sqlx::query_scalar("SELECT unreleased_cards FROM calls WHERE id = $1")
        .bind(call.into_inner())
        .fetch_one(&pool)
        .await
        .map(|v: Vec<Uuid>| v)?;
    assert_eq!(stored, vec![BOB]);

    let visible = || async {
        let c = retriever
            .retrieve(
                &question("how do layers work?"),
                &[],
                &extraction(&[Category::Layers], &[]),
                &judge_core::Tally::new(),
            )
            .await?;
        anyhow::Ok(c.prior.iter().any(|p| p.id == call))
    };
    assert!(!visible().await?, "noted and not out");
    // Out now, but the stored note keeps it out.
    sqlx::query("UPDATE cards SET first_printed = current_date - 1 WHERE oracle_id = $1")
        .bind(BOB)
        .execute(&pool)
        .await?;
    assert!(!visible().await?, "the note outlives the release");
    // A call stored before the note existed: its card's date decides.
    sqlx::query("UPDATE calls SET unreleased_cards = '{}' WHERE id = $1")
        .bind(call.into_inner())
        .execute(&pool)
        .await?;
    assert!(
        visible().await?,
        "first printed before the call: an example"
    );
    sqlx::query(
        "UPDATE cards SET first_printed = (SELECT created_at::date + 1 FROM calls WHERE id = $2) \
         WHERE oracle_id = $1",
    )
    .bind(BOB)
    .bind(call.into_inner())
    .execute(&pool)
    .await?;
    assert!(
        !visible().await?,
        "first printed after the call: never an example"
    );
    Ok(())
}

/// D42: a card outside the database (an eval fixture) is judged as a stored
/// one is: released at zero days, previewed when the CR is its set's and
/// knows its terms, unreleased otherwise.
#[sqlx::test(migrations = "./migrations")]
async fn a_fixture_card_is_assessed_like_a_stored_one(pool: PgPool) -> anyhow::Result<()> {
    use judge_core::{CardStatus, Face, Release};
    seed(&pool).await?;
    sqlx::query("UPDATE rules SET cr_version = to_char(current_date, 'YYYYMMDD')")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO glossary (term, text, cr_version) \
         VALUES ('Creature', 'A card type. See Human and Wizard.', '20260819')",
    )
    .execute(&pool)
    .await?;
    let face = [Face {
        name: "Quorbit Adept".into(),
        oracle_text: "Whenever you quorbit, draw a card.".into(),
        mana_cost: String::new(),
        stats: None,
        color_indicator: judge_core::Colors::default(),
        type_line: "Creature — Human Wizard".into(),
    }];
    let status = |r: Release| r.status();
    let assess = |keywords: &'static [&'static str], days: i32| {
        let pool = pool.clone();
        let face = face.clone();
        async move {
            let keywords: Vec<String> = keywords.iter().map(|k| (*k).to_owned()).collect();
            anyhow::Ok(super::assess_release(&pool, &face, &keywords, days).await?)
        }
    };
    assert_eq!(assess(&[], 0).await?, Release::Released);
    assert_eq!(status(assess(&[], 7).await?), CardStatus::Previewed);
    assert_eq!(
        status(assess(&["Quorbit"], 7).await?),
        CardStatus::Unreleased
    );
    assert_eq!(status(assess(&[], 60).await?), CardStatus::Unreleased);
    Ok(())
}

/// Format legality is material only for a question classified as about it,
/// and a call that cites an entry is live exactly while the card's entry is
/// what it quoted: a banned-list change retires it, and its undoing restores it.
#[sqlx::test(migrations = "./migrations")]
async fn legality_is_loaded_for_its_category_and_retires_on_a_change(
    pool: PgPool,
) -> anyhow::Result<()> {
    seed(&pool).await?;
    let set_legality = async |legalities: serde_json::Value| {
        sqlx::query("UPDATE cards SET legalities = $2 WHERE oracle_id = $1")
            .bind(BONECRUSHER)
            .bind(legalities)
            .execute(&pool)
            .await
    };
    set_legality(serde_json::json!({"modern": "legal", "standard": "banned"})).await?;
    let retriever = PgRetriever::new(pool.clone());
    let store = PgCallStore::new(pool.clone());
    let bonecrusher = judge_core::CardId::new(BONECRUSHER);
    let q = question("is Bonecrusher Giant legal in Standard?");
    let card = super::cards::load_cards(&pool, &[BONECRUSHER]).await?;

    // Any other classification reads no legality at all.
    let other = retriever
        .retrieve(
            &q,
            &card,
            &extraction(&[Category::Layers], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    assert!(other.legality.is_empty());
    assert!(!other.show_color_identity);

    // A secondary category is enough.
    let ctx = retriever
        .retrieve(
            &q,
            &card,
            &extraction(&[Category::Layers, Category::FormatLegality], &[]),
            &judge_core::Tally::new(),
        )
        .await?;
    let entries: Vec<String> = ctx
        .legality(bonecrusher)
        .ok_or_else(|| anyhow::anyhow!("legality not loaded"))?
        .formats
        .iter()
        .map(judge_core::FormatStanding::entry)
        .collect();
    // Color identity follows the categories it decides something in (D51).
    for category in [
        Category::Commander,
        Category::FormatLegality,
        Category::ColorsAndColorIdentity,
    ] {
        let ctx = retriever
            .retrieve(
                &q,
                &card,
                &extraction(&[Category::Layers, category], &[]),
                &judge_core::Tally::new(),
            )
            .await?;
        assert!(ctx.show_color_identity, "{category:?}");
    }
    assert_eq!(entries, ["Standard: banned", "Modern: legal"]);

    let cite = judge_core::Citation::Legality {
        card: bonecrusher,
        quote: judge_core::Quote::try_new("Standard: banned")?,
    };
    let verdict = Verdict::new(
        "No: Bonecrusher Giant is banned in Standard.".into(),
        Confidence::High,
        vec![cite],
        Category::FormatLegality,
    )
    .validate(&ctx, AnswerableSource::Cr)?;
    let call = store
        .persist(&q, &Origin::Web, &verdict, &ctx, &judge_core::Tally::new())
        .await?;
    assert_eq!(retire_unsupported(&pool).await?.retired, 0);

    // Unbanned: the entry the call quoted is no longer the card's.
    set_legality(serde_json::json!({"modern": "legal", "standard": "legal"})).await?;
    assert_eq!(retire_unsupported(&pool).await?.retired, 1);
    let (retired, reason) = retirement_state(&pool, call).await?;
    assert!(
        retired
            && reason
                .as_deref()
                .is_some_and(|r| r.starts_with("unsupported citation: legality")),
        "{reason:?}"
    );

    // Banned again: the same entry, so the call is back.
    set_legality(serde_json::json!({"standard": "banned"})).await?;
    assert_eq!(retire_unsupported(&pool).await?.restored, 1);
    Ok(())
}
