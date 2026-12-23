//! `eval/gold.yaml` schema. An unknown key is an error, so a misspelled list
//! is never read as an empty one.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use judge_core::{Category, CategoryGuess, Confidence, Extraction, RuleId, Source};
use nonempty::NonEmpty;
use serde::Deserialize;

use crate::categories;

/// The gold file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gold {
    /// Provenance notes; not read.
    #[serde(default, rename = "_meta")]
    _meta: serde_yaml_ng::Value,
    /// All questions, in file order.
    pub questions: Vec<GoldQuestion>,
}

/// A card that exists only in the gold file (D42): invented, so no model has
/// seen it, and first printed a fixed number of days after the run, so it is
/// always upcoming. The eval resolves its name to it (`crate::fixtures`) and
/// judges its release against the loaded CR as a stored card's would be.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureCard {
    /// Its full name; one of the question's `cards`, and no real card's.
    pub name: String,
    /// Full type line.
    pub type_line: String,
    /// Mana cost in Scryfall notation.
    #[serde(default)]
    pub mana_cost: String,
    /// Printed power and toughness, which a creature must have.
    #[serde(default)]
    pub power: Option<String>,
    /// See `power`.
    #[serde(default)]
    pub toughness: Option<String>,
    /// Its color identity, as Scryfall's letters; `[]` for a colorless card.
    /// Required: a missing one would be shown as colorless.
    pub color_identity: Vec<judge_core::Color>,
    /// Its Oracle text, reminder text included.
    pub oracle_text: String,
    /// Its keywords, as Scryfall would list them.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// How many days after the run it is first printed (at least 1).
    pub first_printed_in_days: i32,
}

/// How much an expected rule id counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// A correct answer must cite it; recall is scored on these.
    Decisive,
    /// Background a good answer may leave out: reported when cited, never a miss.
    Supporting,
}

/// One rule id a gold question expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expected {
    /// The id (rule or leaf granularity).
    pub id: RuleId,
    /// Decisive or supporting.
    pub weight: Weight,
    /// Other ids stating the same fact, any of which satisfies this one.
    pub equivalents: Vec<RuleId>,
}

/// The sources a correct extraction may name, the first being the one the
/// gold extraction uses. Made only by [`Sources::parse`], so every label is
/// known, none is listed twice and all of them agree on whether the bot
/// answers: a question is never both scored for recall and expected refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources(NonEmpty<Source>);

impl Sources {
    /// Parse the YAML labels (`CR`, `Commander`, `Tournament`, `OutOfScope`,
    /// any case).
    fn parse(q: &str, labels: &NonEmpty<String>) -> anyhow::Result<Self> {
        let parse = |l: &String| -> anyhow::Result<Source> {
            Ok(match l.to_ascii_lowercase().as_str() {
                "cr" => Source::Cr,
                "commander" => Source::Commander,
                "tournament" => Source::Tournament,
                "outofscope" | "out_of_scope" => Source::OutOfScope,
                _ => anyhow::bail!(
                    "question {q}: source {l:?} is not CR, Commander, Tournament or OutOfScope"
                ),
            })
        };
        let sources = NonEmpty {
            head: parse(&labels.head)?,
            tail: labels
                .tail
                .iter()
                .map(parse)
                .collect::<anyhow::Result<_>>()?,
        };
        for (i, s) in sources.iter().enumerate() {
            anyhow::ensure!(
                !sources.iter().take(i).any(|t| t == s),
                "question {q}: source {} is listed twice",
                label(*s)
            );
            anyhow::ensure!(
                s.is_answerable() == sources.head.is_answerable(),
                "question {q}: sources {} and {} disagree on whether the bot answers",
                label(sources.head),
                label(*s)
            );
        }
        Ok(Self(sources))
    }

    /// One source, which is always valid.
    #[cfg(test)]
    #[must_use]
    pub fn single(s: Source) -> Self {
        Self(NonEmpty::new(s))
    }

    /// The source the gold extraction uses: the first listed.
    #[must_use]
    pub fn primary(&self) -> Source {
        self.0.head
    }

    /// Whether an extraction naming `actual` has the source right.
    #[must_use]
    pub fn accepts(&self, actual: Source) -> bool {
        self.0.contains(&actual)
    }

    /// Whether the bot is supposed to answer (every source agrees).
    #[must_use]
    pub fn is_answerable(&self) -> bool {
        self.0.head.is_answerable()
    }

    /// The labels as the gold file writes them, `CR | Commander`.
    #[must_use]
    pub fn label(&self) -> String {
        self.0
            .iter()
            .map(|s| label(*s))
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

/// A source's label as the gold file writes it.
fn label(s: Source) -> &'static str {
    match s {
        Source::Cr => "CR",
        Source::Commander => "Commander",
        Source::Tournament => "Tournament",
        Source::OutOfScope => "OutOfScope",
    }
}

/// One label or a list of them, as `source` is written.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    /// `source: CR`.
    One(String),
    /// `source: [CR, Commander]`.
    Many(Vec<String>),
}

/// One gold question, validated: made only from [`RawQuestion`], so every
/// id parses, no id is both decisive and supporting, and every equivalent
/// hangs off an expected id.
#[derive(Debug, Deserialize)]
#[serde(try_from = "RawQuestion")]
pub struct GoldQuestion {
    /// Stable id, e.g. `layers-blood-moon-tron`.
    pub id: String,
    /// The question as a user would write it.
    pub question: String,
    /// Full card names involved.
    pub cards: Vec<String>,
    /// Nicknames / partial names the question uses.
    pub nicknames_used: Vec<String>,
    /// Free-form category labels (mapped onto `judge_core::Category` best-effort).
    pub categories: Vec<String>,
    /// The acceptable sources: `CR`, `Commander`, `Tournament` or
    /// `OutOfScope`, one or a list (a question about two formats may be
    /// either).
    pub sources: Sources,
    /// Expected rule ids, decisive first, each in file order.
    pub expected: Vec<Expected>,
    /// The reference answer, for side-by-side human review.
    pub expected_answer: String,
    /// Cards the answer must note as unreleased (D42), each one of `cards`.
    /// The question was written while they were previewed and not covered by
    /// the loaded CR; once one is out or covered, the question is stale.
    pub unreleased: Vec<String>,
    /// Invented cards the question names (D42).
    pub fixture_cards: Vec<FixtureCard>,
    /// Legality entries the answer must cite (D44), each written as the
    /// material prints it: `Commander: banned`. They are of real cards, so a
    /// banned-list change makes the question stale.
    pub legality: Vec<String>,
}

/// A gold question as written in YAML.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestion {
    id: String,
    question: String,
    #[serde(default)]
    cards: Vec<String>,
    #[serde(default)]
    nicknames_used: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
    /// One label, or a list when more than one is correct; the first is the
    /// one the gold extraction uses.
    source: OneOrMany,
    /// Rule ids a correct answer must cite.
    #[serde(default)]
    decisive_rule_ids: Vec<YamlScalar>,
    /// Rule ids a good answer may leave out.
    #[serde(default)]
    supporting_rule_ids: Vec<YamlScalar>,
    #[serde(default)]
    expected_answer: String,
    /// Cards the answer must note as unreleased (D42).
    #[serde(default)]
    unreleased: Vec<String>,
    /// Invented cards the question names (D42).
    #[serde(default)]
    fixture_cards: Vec<FixtureCard>,
    /// Legality entries the answer must cite (D44), `Format: status`.
    #[serde(default)]
    legality: Vec<String>,
    /// Alternate rule ids that also satisfy an expected id: the same fact
    /// stated elsewhere in the CR (e.g. `"707.2": ["613.2c"]`). Keys must be
    /// quoted and name a decisive or supporting id.
    #[serde(default)]
    equivalent_rule_ids: std::collections::BTreeMap<String, Vec<YamlScalar>>,
    /// Why the question is in the set; not read.
    #[serde(default, rename = "rationale")]
    _rationale: Option<String>,
    /// The verifier's audit note; not read.
    #[serde(default, rename = "verifier_note")]
    _verifier_note: Option<String>,
}

/// A quoted (or letter-suffixed) scalar that is a valid `RuleId`. A float
/// cannot round-trip a trailing zero (`613.10` would silently become
/// `613.1`), so an unquoted id is rejected.
fn rule_id(q: &str, what: &str, s: &YamlScalar) -> anyhow::Result<RuleId> {
    if let YamlScalar::Number(n) = s {
        anyhow::bail!(
            "question {q}: {what} {n} is unquoted; write it as '{n}' (a float drops trailing zeros)"
        );
    }
    RuleId::try_new(s.as_text())
        .with_context(|| format!("question {q}: bad {what} {:?}", s.as_text()))
}

impl TryFrom<RawQuestion> for GoldQuestion {
    type Error = anyhow::Error;

    fn try_from(raw: RawQuestion) -> anyhow::Result<Self> {
        let q = raw.id.as_str();
        let labels = match raw.source {
            OneOrMany::One(l) => NonEmpty::new(l),
            OneOrMany::Many(ls) => NonEmpty::from_vec(ls)
                .with_context(|| format!("question {q}: source is an empty list"))?,
        };
        let sources = Sources::parse(q, &labels)?;
        let mut expected: Vec<Expected> = Vec::new();
        for (list, weight, what) in [
            (&raw.decisive_rule_ids, Weight::Decisive, "decisive rule id"),
            (
                &raw.supporting_rule_ids,
                Weight::Supporting,
                "supporting rule id",
            ),
        ] {
            for s in list {
                let id = rule_id(q, what, s)?;
                anyhow::ensure!(
                    !expected.iter().any(|e| e.id == id),
                    "question {q}: rule id {id} is listed twice (an id is in one list, once)"
                );
                expected.push(Expected {
                    id,
                    weight,
                    equivalents: Vec::new(),
                });
            }
        }
        for (k, alts) in &raw.equivalent_rule_ids {
            let key = RuleId::try_new(k.trim().to_owned())
                .with_context(|| format!("question {q}: bad equivalent_rule_ids key {k:?}"))?;
            let alts = alts
                .iter()
                .map(|a| rule_id(q, &format!("equivalent id under {key}"), a))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let Some(e) = expected.iter_mut().find(|e| e.id == key) else {
                anyhow::bail!(
                    "question {q}: equivalent_rule_ids key {key} is not a decisive or supporting rule id"
                );
            };
            anyhow::ensure!(
                e.equivalents.is_empty(),
                "question {q}: equivalent_rule_ids key {key} is listed twice"
            );
            e.equivalents = alts;
        }
        for name in &raw.unreleased {
            anyhow::ensure!(
                raw.cards.contains(name),
                "question {q}: unreleased card {name:?} is not one of its cards"
            );
        }
        for f in &raw.fixture_cards {
            anyhow::ensure!(
                raw.cards.contains(&f.name),
                "question {q}: fixture card {:?} is not one of its cards",
                f.name
            );
            anyhow::ensure!(
                f.first_printed_in_days >= 1,
                "question {q}: fixture card {:?} must be first printed at least a day after the run",
                f.name
            );
            anyhow::ensure!(
                !f.type_line.trim().is_empty() && !f.oracle_text.trim().is_empty(),
                "question {q}: fixture card {:?} needs a type line and Oracle text",
                f.name
            );
        }
        for entry in &raw.legality {
            let status = entry.split_once(": ").map(|(_, status)| status);
            anyhow::ensure!(
                matches!(
                    status,
                    Some("legal" | "not legal" | "banned" | "restricted")
                ),
                "question {q}: legality entry {entry:?} is not `Format: status`, with a status of \
                 legal, not legal, banned or restricted"
            );
        }
        Ok(Self {
            unreleased: raw.unreleased,
            fixture_cards: raw.fixture_cards,
            legality: raw.legality,
            id: raw.id,
            question: raw.question,
            cards: raw.cards,
            nicknames_used: raw.nicknames_used,
            categories: raw.categories,
            sources,
            expected,
            expected_answer: raw.expected_answer,
        })
    }
}

impl GoldQuestion {
    /// Expected ids of one weight, as text, in file order.
    #[must_use]
    pub fn ids(&self, weight: Weight) -> Vec<String> {
        self.expected
            .iter()
            .filter(|e| e.weight == weight)
            .map(|e| e.id.to_string())
            .collect()
    }

    /// Every expected id, decisive first, as text.
    #[must_use]
    pub fn all_ids(&self) -> Vec<String> {
        self.expected.iter().map(|e| e.id.to_string()).collect()
    }

    /// Equivalent ids per expected id, as text, for scoring.
    #[must_use]
    pub fn equivalents(&self) -> crate::score::Equivalents {
        self.expected
            .iter()
            .filter(|e| !e.equivalents.is_empty())
            .map(|e| {
                (
                    e.id.to_string(),
                    e.equivalents.iter().map(ToString::to_string).collect(),
                )
            })
            .collect()
    }

    /// Whether the bot is supposed to answer (and so retrieval is scored).
    #[must_use]
    pub fn is_answerable(&self) -> bool {
        self.sources.is_answerable()
    }

    /// The `Extraction` a perfect extractor would produce from the gold
    /// fields: full card names as spans, category labels as concepts and
    /// (mapped best-effort) as medium-confidence guesses, the first as
    /// `primary` (`other` at low confidence if none maps). Shared by the
    /// `recall` evaluator and the `--gold-extraction` answer run.
    #[must_use]
    pub fn extraction(&self) -> Extraction {
        let mut mapped = categories::map_labels(&self.id, &self.categories).into_iter();
        let primary = mapped.next().map_or(
            CategoryGuess {
                category: Category::Other,
                confidence: Confidence::Low,
            },
            |category| CategoryGuess {
                category,
                confidence: Confidence::Medium,
            },
        );
        let secondary = mapped
            .take(Extraction::MAX_SECONDARY)
            .map(|category| CategoryGuess {
                category,
                confidence: Confidence::Medium,
            })
            .collect();
        Extraction {
            card_spans: self.cards.clone(),
            concepts: self
                .categories
                .iter()
                .map(|c| c.replace(['-', '_'], " "))
                .collect(),
            primary,
            secondary,
            source: self.sources.primary(),
        }
    }
}

/// A YAML scalar that may have been written unquoted (`613.8` parses as a
/// float). Only [`rule_id`] reads one, and it rejects the unquoted form.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum YamlScalar {
    /// Quoted or letter-suffixed ids.
    Text(String),
    /// Unquoted `613.8`-style ids (rejected on load).
    Number(serde_yaml_ng::Number),
}

impl YamlScalar {
    /// The id as text.
    fn as_text(&self) -> String {
        match self {
            YamlScalar::Text(s) => s.trim().to_owned(),
            YamlScalar::Number(n) => n.to_string(),
        }
    }
}

/// `eval/gold.yaml` relative to the working directory, else relative to the workspace.
#[must_use]
pub fn default_path() -> PathBuf {
    let cwd = PathBuf::from("eval/gold.yaml");
    if cwd.exists() {
        return cwd;
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/gold.yaml")
}

/// Parse the gold file.
///
/// # Errors
/// If the file cannot be read or does not match the schema.
pub fn load(path: &Path) -> anyhow::Result<Gold> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_yaml_ng::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(fields: &str) -> anyhow::Result<GoldQuestion> {
        Ok(serde_yaml_ng::from_str(&format!(
            "id: a\nquestion: q\nsource: CR\n{fields}"
        ))?)
    }

    fn err(fields: &str) -> String {
        question(fields).err().map_or_default(|e| format!("{e:#}"))
    }

    fn sourced(source: &str) -> anyhow::Result<GoldQuestion> {
        Ok(serde_yaml_ng::from_str(&format!(
            "id: a\nquestion: q\nsource: {source}\n"
        ))?)
    }

    #[test]
    fn a_question_may_accept_more_than_one_source() -> anyhow::Result<()> {
        let one = sourced("commander")?;
        assert!(one.sources.accepts(Source::Commander));
        assert!(!one.sources.accepts(Source::Cr));
        let two = sourced("[Commander, CR]")?;
        assert_eq!(two.sources.primary(), Source::Commander);
        assert_eq!(two.extraction().source, Source::Commander);
        assert!(two.sources.accepts(Source::Cr) && two.sources.accepts(Source::Commander));
        assert!(!two.sources.accepts(Source::Tournament));
        assert_eq!(two.sources.label(), "Commander | CR");
        assert!(two.is_answerable());
        assert!(
            sourced("[Tournament, OutOfScope]")?
                .sources
                .accepts(Source::OutOfScope)
        );
        Ok(())
    }

    #[test]
    fn a_bad_source_list_is_rejected() {
        let err = |s: &str| sourced(s).err().map_or_default(|e| format!("{e:#}"));
        assert!(err("Cr2").contains("is not CR, Commander"));
        assert!(err("[]").contains("empty list"));
        assert!(err("[CR, cr]").contains("listed twice"));
        assert!(err("[CR, Tournament]").contains("disagree"));
    }

    #[test]
    fn unquoted_and_malformed_ids_are_rejected() -> anyhow::Result<()> {
        let q =
            question("decisive_rule_ids: ['613.10', 614.1c]\nsupporting_rule_ids: ['704.5aa']\n")?;
        assert_eq!(q.ids(Weight::Decisive), vec!["613.10", "614.1c"]);
        assert_eq!(q.ids(Weight::Supporting), vec!["704.5aa"]);
        assert!(err("decisive_rule_ids: [613.10]\n").contains("unquoted"));
        assert!(err("supporting_rule_ids: [613.10]\n").contains("unquoted"));
        assert!(!err("decisive_rule_ids: ['61.1']\n").is_empty());
        Ok(())
    }

    #[test]
    fn the_lists_are_disjoint_and_equivalents_hang_off_either() -> anyhow::Result<()> {
        assert!(
            err("decisive_rule_ids: ['702.19']\nsupporting_rule_ids: ['702.19']\n")
                .contains("listed twice")
        );
        let q = question(
            "decisive_rule_ids: ['707.2']\nsupporting_rule_ids: [704.6c]\n\
             equivalent_rule_ids:\n  '707.2': [613.2c]\n  704.6c: [903.10a]\n",
        )?;
        assert_eq!(q.equivalents().len(), 2);
        assert!(
            err("decisive_rule_ids: ['707.2']\nequivalent_rule_ids:\n  '702.19': [702.19b]\n")
                .contains("is not a decisive or supporting")
        );
        assert!(
            err("decisive_rule_ids: ['707.2']\nequivalent_rule_ids:\n  '707.2': [613.20]\n")
                .contains("unquoted")
        );
        // Two keys naming one id would silently drop one list of alternates.
        assert!(
            err("decisive_rule_ids: ['707.2']\nequivalent_rule_ids:\n  '707.2': [613.2c]\n  ' 707.2': [613.2a]\n")
                .contains("is listed twice")
        );
        Ok(())
    }

    #[test]
    fn a_fixture_card_is_one_of_the_questions_cards_and_always_upcoming() -> anyhow::Result<()> {
        let card = "  - name: Quorbit Adept\n    type_line: Creature — Human Wizard\n    color_identity: [U]\n    oracle_text: Draw.\n";
        let q = question(&format!(
            "cards: [Quorbit Adept]\nfixture_cards:\n{card}    first_printed_in_days: 60\n"
        ))?;
        assert_eq!(q.fixture_cards.len(), 1);
        assert!(
            err(&format!(
                "cards: [Other]\nfixture_cards:\n{card}    first_printed_in_days: 60\n"
            ))
            .contains("is not one of its cards")
        );
        assert!(
            err(&format!(
                "cards: [Quorbit Adept]\nfixture_cards:\n{card}    first_printed_in_days: 0\n"
            ))
            .contains("at least a day")
        );
        Ok(())
    }

    #[test]
    fn a_legality_entry_is_a_format_and_a_status() -> anyhow::Result<()> {
        let q = question("legality: ['Vintage: restricted', 'Pauper Commander: not legal']\n")?;
        assert_eq!(
            q.legality,
            ["Vintage: restricted", "Pauper Commander: not legal"]
        );
        for bad in [
            "banned",
            "Modern banned",
            "Modern: suspended",
            "Modern:banned",
        ] {
            assert!(
                err(&format!("legality: ['{bad}']\n")).contains("is not `Format: status`"),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn an_unreleased_card_must_be_one_of_the_questions_cards() -> anyhow::Result<()> {
        let q = question("cards: [Seven of Nine]\nunreleased: [Seven of Nine]\n")?;
        assert_eq!(q.unreleased, vec!["Seven of Nine"]);
        assert!(
            err("cards: [Seven of Nine]\nunreleased: [Borg Queen]\n")
                .contains("is not one of its cards")
        );
        Ok(())
    }

    /// The old single list, or a misspelled key, is an error rather than
    /// silently expecting nothing.
    #[test]
    fn unknown_keys_are_rejected() {
        assert!(err("expected_rule_ids: ['702.19']\n").contains("unknown field"));
        assert!(err("decisive_rule_id: ['702.19']\n").contains("unknown field"));
    }

    #[test]
    fn shipped_gold_file_loads() -> anyhow::Result<()> {
        let gold = load(&default_path())?;
        let decisive: usize = gold
            .questions
            .iter()
            .map(|q| q.ids(Weight::Decisive).len())
            .sum();
        let supporting: usize = gold
            .questions
            .iter()
            .map(|q| q.ids(Weight::Supporting).len())
            .sum();
        assert_eq!((decisive, supporting), (49, 50));
        Ok(())
    }
}
