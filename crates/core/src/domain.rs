//! Domain types (ARCHITECTURE.md §5). Newtypes carry their invariants;
//! enums are exhaustive; nothing here is nullable.

use nonempty::NonEmpty;
use nutype::nutype;
use regex::Regex;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, fmt, sync::LazyLock};
use uuid::Uuid;

use crate::preview::{CardStatus, Release};
use crate::{Category, Colors, Stats, quote};

/// Regex for `RuleId`: `702` | `702.19` | `702.19b` | `704.5aa` (the CR runs
/// past `z` into two-letter sub-rules). ASCII digits only: the `regex` crate's
/// `\d` would accept any Unicode `Nd` digit, which can never match a
/// `rules.id` row. Shared by the nutype validator below.
pub const RULE_ID_PATTERN: &str = r"^[0-9]{3}(\.[0-9]+[a-z]{0,2})?$";
/// Regex for `CrVersion`: the CR effective date as `YYYYMMDD` (ASCII digits).
pub const CR_VERSION_PATTERN: &str = r"^[0-9]{8}$";

static RULE_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(
        clippy::expect_used,
        reason = "the pattern is a constant: an invalid one panics in every test that uses it"
    )]
    Regex::new(RULE_ID_PATTERN).expect("RULE_ID_PATTERN is a valid regex")
});
static CR_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(
        clippy::expect_used,
        reason = "the pattern is a constant: an invalid one panics in every test that uses it"
    )]
    Regex::new(CR_VERSION_PATTERN).expect("CR_VERSION_PATTERN is a valid regex")
});

/// A Comprehensive Rules identifier such as `702.19`, `702.19b` or `704.5aa`.
#[nutype(
    sanitize(trim),
    validate(regex = RULE_ID_RE),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef)
)]
pub struct RuleId(String);

impl JsonSchema for RuleId {
    fn schema_name() -> Cow<'static, str> {
        "RuleId".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            // No "pattern": Anthropic's structured-output subset rejects it. nutype
            // still enforces RULE_ID_PATTERN when the response is deserialized.
            "description": "Comprehensive Rules id such as 702.19 or 702.19b (three digits, optional .number and one or two letters)"
        })
    }
}

/// Scryfall `oracle_id`.
#[nutype(derive(
    Clone,
    Copy,
    Debug,
    Display,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Hash,
    AsRef
))]
pub struct CardId(Uuid);

impl JsonSchema for CardId {
    fn schema_name() -> Cow<'static, str> {
        "CardId".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "format": "uuid", "description": "Scryfall oracle_id" })
    }
}

/// Identifier of a persisted call (question + verdict).
#[nutype(derive(
    Clone,
    Copy,
    Debug,
    Display,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Hash,
    AsRef
))]
pub struct CallId(Uuid);

impl JsonSchema for CallId {
    fn schema_name() -> Cow<'static, str> {
        "CallId".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "format": "uuid", "description": "Prior call id" })
    }
}

/// Identity of a Scryfall ruling: a content hash, see [`ruling_key`].
///
/// Scryfall gives rulings no id, only a position in the card's list, and that
/// position shifts whenever a ruling is added or removed ahead of it. A citation
/// keyed by position would then silently point at a different ruling. Keyed by
/// content, a reindexed ruling is the same ruling and a reworded one is a new
/// one — which is what a citation's verbatim quote already assumes.
///
/// Eight bytes, shown and stored as 16 lowercase hex digits. Backing it with
/// bytes rather than a validated string means [`ruling_key`] has no failure
/// path at all: the only way to construct one from text is [`FromStr`], which
/// is where the model's copy of a label is checked.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RulingKey([u8; 8]);

/// The text was not 16 hex digits.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ruling key must be 16 hex digits, got {0:?}")]
pub struct InvalidRulingKey(String);

impl fmt::Display for RulingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for RulingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RulingKey({self})")
    }
}

impl std::str::FromStr for RulingKey {
    type Err = InvalidRulingKey;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let bad = || InvalidRulingKey(s.to_owned());
        if s.len() != 16
            || !s
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(bad());
        }
        let mut out = [0u8; 8];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = s
                .get(2 * i..2 * i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(bad)?;
        }
        Ok(Self(out))
    }
}

impl Serialize for RulingKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RulingKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for RulingKey {
    fn schema_name() -> Cow<'static, str> {
        "RulingKey".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            // No "pattern": Anthropic's structured-output subset rejects it.
            "description": "Ruling key: the 16 hex characters from the ruling's label [ruling <key>]"
        })
    }
}

/// The one definition of a ruling's identity: the first 64 bits of SHA-256 over
/// `published_at` (`YYYY-MM-DD`), a newline and `text`.
///
/// Both fields, because Scryfall publishes the same sentence under one card on
/// different dates (~95 cards as of 2026-09) and the two are distinct rulings.
/// The ingest loader computes this on write, the migration that introduced the
/// column computed it in SQL, and a test in the bot crate pins the two together.
#[must_use]
pub fn ruling_key(published_at: &str, text: &str) -> RulingKey {
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(published_at.as_bytes());
    hasher.update(b"\n");
    hasher.update(text.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    let [k0, k1, k2, k3, k4, k5, k6, k7, ..] = digest;
    RulingKey([k0, k1, k2, k3, k4, k5, k6, k7])
}

/// A fingerprint of a card's current Oracle text across all its faces: the
/// first 64 bits of SHA-256 over each face's text, each followed by a newline,
/// as 16 lowercase hex digits (the same shape as a [`RulingKey`]).
///
/// Persisted with a call for every card in its context, so the retirement pass
/// can tell that a card the answer was *about* has since been reworded even
/// when the answer cited only the CR — the common shape, and the one case an
/// erratum would otherwise leave undetected. Name, type line, mana cost, printed
/// stats and colors are excluded: they are not what a ruling turns on, and an errata'd name is
/// exactly the kind of change that must not retire a correct answer.
#[must_use]
pub fn oracle_fingerprint(card: &Card) -> String {
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    for f in &card.faces {
        hasher.update(f.oracle_text.as_bytes());
        hasher.update(b"\n");
    }
    let digest: [u8; 32] = hasher.finalize().into();
    let [k0, k1, k2, k3, k4, k5, k6, k7, ..] = digest;
    RulingKey([k0, k1, k2, k3, k4, k5, k6, k7]).to_string()
}

/// Comprehensive Rules version, as its effective date `YYYYMMDD`.
#[nutype(
    sanitize(trim),
    validate(regex = CR_VERSION_RE),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, Hash, AsRef)
)]
pub struct CrVersion(String);

impl JsonSchema for CrVersion {
    fn schema_name() -> Cow<'static, str> {
        "CrVersion".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        // No "pattern" (unsupported by Anthropic); nutype validates on deserialize.
        json_schema!({ "type": "string", "description": "CR effective date as eight digits, YYYYMMDD" })
    }
}

impl CrVersion {
    /// The effective date as `YYYY-MM-DD`: `20260819` → `2026-08-19`.
    #[must_use]
    pub fn date(&self) -> String {
        let v = self.as_ref();
        // Eight ASCII digits by the validator, so every slice is there.
        match (v.get(0..4), v.get(4..6), v.get(6..8)) {
            (Some(y), Some(m), Some(d)) => format!("{y}-{m}-{d}"),
            _ => v.to_owned(),
        }
    }
}

/// Scryfall card layout (variant names mirror Scryfall's `layout` values).
#[expect(
    missing_docs,
    reason = "the variants mirror Scryfall's `layout` values"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    Normal,
    Split,
    Flip,
    Transform,
    ModalDfc,
    Meld,
    Leveler,
    Class,
    Case,
    Saga,
    Adventure,
    Mutate,
    Prototype,
    Prepare,
    Battle,
    Planar,
    Scheme,
    Vanguard,
    Token,
    DoubleFacedToken,
    Emblem,
    Augment,
    Host,
    ArtSeries,
    ReversibleCard,
}

/// One face of a card. Single-faced cards have exactly one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Face {
    /// Face name.
    pub name: String,
    /// Current Oracle text.
    pub oracle_text: String,
    /// Mana cost in Scryfall notation, e.g. `{1}{B}`.
    pub mana_cost: String,
    /// Full type line.
    pub type_line: String,
    /// Printed power and toughness, loyalty or defense. `None` for a face with
    /// no number box, and for one stored before these were loaded.
    #[serde(default)]
    pub stats: Option<Stats>,
    /// Its color indicator (CR 204); empty when it has none.
    #[serde(default)]
    pub color_indicator: Colors,
}

/// A card a question was resolved to, as a reply names it ("Cards: …"): what
/// the judge took the question's card names to mean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRef {
    /// Scryfall oracle id.
    pub id: CardId,
    /// Full card name.
    pub name: String,
    /// Whether it was out when the question was answered, and whether the
    /// loaded CR covered it (D42). A reply notes the `Unreleased` ones.
    #[serde(default)]
    pub status: CardStatus,
}

impl From<&Card> for CardRef {
    fn from(c: &Card) -> Self {
        Self {
            id: c.id,
            name: c.name.clone(),
            status: c.release.status(),
        }
    }
}

/// A card as identified by its oracle id, with all faces. (`JsonSchema` is
/// for the agent tool surface; `NonEmpty` is mapped to `Vec` there because
/// `nonempty` has no schemars support.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Card {
    /// Scryfall oracle id.
    pub id: CardId,
    /// Full card name.
    pub name: String,
    /// Scryfall layout.
    pub layout: Layout,
    /// All faces; single-faced cards have exactly one.
    #[schemars(with = "Vec<Face>")]
    pub faces: NonEmpty<Face>,
    /// Its color identity (CR 903.4), as Scryfall computes it; empty is
    /// colorless. `None` when it is not known, which is not the same: a card
    /// stored in a session before this was loaded, or a list that names
    /// something other than a color.
    #[serde(default)]
    pub color_identity: Option<Colors>,
    /// Whether it is out yet, as of the day it was loaded (D42). Absent in
    /// what older builds stored: released.
    #[serde(default)]
    pub release: Release,
}

/// Which rules body a question falls under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Comprehensive Rules.
    Cr,
    /// Commander format rules (CR 903 + Commander Rules Committee).
    Commander,
    /// Tournament policy (MTR/IPG). Not covered by the prototype.
    Tournament,
    /// Not a Magic rules question.
    OutOfScope,
}

impl Source {
    /// Whether the bot answers questions from this source at all.
    #[must_use]
    pub const fn is_answerable(self) -> bool {
        self.answerable().is_some()
    }

    /// The answerable subset, or `None` for `Tournament` / `OutOfScope`. A
    /// `Verdict` can only be validated against an [`AnswerableSource`], so the
    /// "not answerable" branch has to be taken before synthesis is reached.
    #[must_use]
    pub const fn answerable(self) -> Option<AnswerableSource> {
        match self {
            Source::Cr => Some(AnswerableSource::Cr),
            Source::Commander => Some(AnswerableSource::Commander),
            Source::Tournament | Source::OutOfScope => None,
        }
    }
}

/// The rules bodies the bot answers from: [`Source`] minus the variants
/// `judge()` refuses. Stamped onto a verdict from the *extraction* (the model
/// never reports it at synthesis time), so a verdict's source cannot disagree
/// with the classification and every verdict must cite something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerableSource {
    /// Comprehensive Rules.
    Cr,
    /// Commander format rules (CR 903 + Commander Rules Committee).
    Commander,
}

impl From<AnswerableSource> for Source {
    fn from(s: AnswerableSource) -> Self {
        match s {
            AnswerableSource::Cr => Source::Cr,
            AnswerableSource::Commander => Source::Commander,
        }
    }
}

/// Model self-reported confidence in a verdict.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Model is unsure; rendering should say so.
    Low,
    /// Reasonably sure.
    Medium,
    /// Sure.
    High,
}

/// How a card-name span was matched to a card (resolution order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchedVia {
    /// Hand-curated nickname table.
    Alias,
    /// A word-suffix or single word of a multi-word span is a nickname in the
    /// alias table and nothing else in the span is ("mirage LED" → `led`):
    /// a printing / set / frame qualifier in front of a nickname.
    AliasSuffix,
    /// `[[Card Name]]` syntax.
    Bracket,
    /// Exact current name.
    Exact,
    /// Old / errata'd printed name.
    PrintedName,
    /// The part of a name before its first comma (`Ragavan` for
    /// "Ragavan, Nimble Pilferer"): how legendary cards are usually referred to.
    ShortName,
    /// The part of a face name after its first comma, a leading "the"
    /// dropped on both sides (`mind sculptor` for "Jace, the Mind Sculptor",
    /// `Nimble Pilferer` for "Ragavan, Nimble Pilferer"): the other half of a
    /// legendary card's name, which players and the extractor also write alone.
    /// Two words or more, and only ever offered when another card's name
    /// holds the same words ("Grand Arbiter").
    Epithet,
    /// `pg_trgm` similarity.
    Fuzzy,
}

/// An ambiguous span with its candidate cards ("did you mean…?").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ambiguous {
    /// The span as the user wrote it.
    pub query: String,
    /// Cards it could refer to.
    #[schemars(with = "Vec<Card>")]
    pub candidates: NonEmpty<Card>,
}

/// Outcome of resolving one card-name span. Never guesses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Resolution {
    /// Exactly one card matched.
    Resolved {
        /// The card.
        card: Card,
        /// Which step of the resolution order matched.
        via: MatchedVia,
    },
    /// Several cards matched; ask the user.
    Ambiguous {
        /// The span as written.
        query: String,
        /// Cards it could be.
        #[schemars(with = "Vec<Card>")]
        candidates: NonEmpty<Card>,
        /// Which step produced the candidates. `Fuzzy` candidates are trigram
        /// neighbours, not names the user could have meant, so `judge()` never
        /// treats a fuzzy-ambiguous span as a duplicate of a resolved card.
        via: MatchedVia,
    },
    /// Nothing matched.
    NotFound {
        /// The span as written.
        query: String,
    },
}

/// A citation's quoted span: never empty and never only whitespace.
///
/// A blank quote names no span of anything, so it is refused where the model's
/// JSON is parsed rather than later in validation. The difference is which
/// retry notice the model gets: an unparseable element is a
/// [`MalformedCitation`], whose notice names the placeholder habit ("do not
/// emit empty citations"), where a parsed citation with a blank quote was a
/// bad citation whose notice could only say the reference was not found. Every
/// quote validation ever stored is the source's own non-blank span, so stored
/// calls still read back.
///
/// The model-facing schema is exactly `String`'s, as for [`crate::verdict::Citations`]:
/// the pinned Anthropic request fixtures do not move, and the check lives
/// entirely on the reading side.
#[nutype(
    validate(with = not_blank, error = BlankQuote),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, Hash, AsRef)
)]
pub struct Quote(String);

/// The quote was empty or only whitespace.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("quote is empty or only whitespace.")]
pub struct BlankQuote;

fn not_blank(s: &str) -> Result<(), BlankQuote> {
    if s.trim().is_empty() {
        Err(BlankQuote)
    } else {
        Ok(())
    }
}

impl JsonSchema for Quote {
    fn schema_name() -> Cow<'static, str> {
        String::schema_name()
    }
    fn schema_id() -> Cow<'static, str> {
        String::schema_id()
    }
    fn json_schema(g: &mut SchemaGenerator) -> Schema {
        String::json_schema(g)
    }
    fn inline_schema() -> bool {
        String::inline_schema()
    }
}

/// A typed reference plus the exact span quoted from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(transform = kind_first)]
pub enum Citation {
    /// A Comprehensive Rules chunk.
    Rule {
        /// Rule id.
        id: RuleId,
        /// Verbatim span of the rule.
        quote: Quote,
    },
    /// A Scryfall ruling of `card`, identified by content ([`ruling_key`]).
    ScryfallRuling {
        /// The card.
        card: CardId,
        /// The ruling's key, copied from its `[ruling <key>]` label.
        ruling: RulingKey,
        /// Verbatim span of the ruling.
        quote: Quote,
    },
    /// A prior rated call (example, never an authority).
    PriorCall {
        /// Call id.
        id: CallId,
        /// Verbatim span of the call's answer.
        quote: Quote,
    },
    /// The current Oracle text of face `face` of `card`, for answers that
    /// hinge on the card's current wording (errata, "what does it do now").
    /// The face *name* is not quotable: a name carries no rule content, so a
    /// name-only citation would satisfy "cite something" with nothing.
    OracleText {
        /// The card.
        card: CardId,
        /// Face index (0 for single-faced cards).
        face: u32,
        /// Verbatim span of that face's Oracle text.
        quote: Quote,
    },
    /// `card`'s status in one format, from the material's Format legality
    /// section, which is there only for a question about legality. The quote
    /// is one whole entry of the card's `[legality <uuid>]` line, such as
    /// `Modern: banned`; a part of an entry is refused.
    // This comment is the schema's description, so the model reads it.
    Legality {
        /// The card.
        card: CardId,
        /// The whole `Format: status` entry.
        quote: Quote,
    },
}

/// Moves `kind` to the front of every variant's `properties`.
///
/// Schemas are emitted in declaration order (schemars `preserve_order`), but
/// an internally tagged enum's tag is appended last. A backend that enforces
/// the schema makes the model write keys in that order, so without this it
/// writes a citation's id and quote before saying what kind of citation it
/// is, against the prompt's `{"kind": …, "id": …, "quote": …}`. Opus 5.5 did
/// that with the values one key over: `{"id":"rule","kind":"rule","quote":"613.8"}`.
fn kind_first(schema: &mut Schema) {
    for combinator in ["oneOf", "anyOf"] {
        let Some(variants) = schema.get_mut(combinator).and_then(Value::as_array_mut) else {
            continue;
        };
        for variant in variants {
            let Some(props) = variant.get_mut("properties").and_then(Value::as_object_mut) else {
                continue;
            };
            let rest = std::mem::take(props);
            let (kind, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(k, _)| k == "kind");
            props.extend(kind.into_iter().chain(others));
        }
    }
}

impl Citation {
    /// The quoted span, whatever the reference kind.
    #[must_use]
    pub fn quote(&self) -> &str {
        match self {
            Citation::Rule { quote, .. }
            | Citation::ScryfallRuling { quote, .. }
            | Citation::PriorCall { quote, .. }
            | Citation::OracleText { quote, .. }
            | Citation::Legality { quote, .. } => quote.as_ref(),
        }
    }

    /// Whether `other` cites the same rule, ruling, call, card face or
    /// legality line, whatever either quotes.
    #[must_use]
    pub fn same_reference(&self, other: &Self) -> bool {
        match (self, other) {
            (Citation::Rule { id: a, .. }, Citation::Rule { id: b, .. }) => a == b,
            (
                Citation::ScryfallRuling {
                    card: a, ruling: x, ..
                },
                Citation::ScryfallRuling {
                    card: b, ruling: y, ..
                },
            ) => a == b && x == y,
            (Citation::PriorCall { id: a, .. }, Citation::PriorCall { id: b, .. }) => a == b,
            (
                Citation::OracleText {
                    card: a, face: x, ..
                },
                Citation::OracleText {
                    card: b, face: y, ..
                },
            ) => a == b && x == y,
            (Citation::Legality { card: a, .. }, Citation::Legality { card: b, .. }) => a == b,
            (
                Citation::Rule { .. }
                | Citation::ScryfallRuling { .. }
                | Citation::PriorCall { .. }
                | Citation::OracleText { .. }
                | Citation::Legality { .. },
                _,
            ) => false,
        }
    }

    /// Whether this citation already shows everything `other` would: the
    /// same reference, and a quote that contains `other`'s. A reply's
    /// citation that an earlier call of its chain restates is not stored or
    /// shown again. A legality quote is one whole entry, so only an equal
    /// one restates it (`Modern: banned` is not part of another format's).
    #[must_use]
    pub fn restates(&self, other: &Self) -> bool {
        if !self.same_reference(other) {
            return false;
        }
        match self {
            Citation::Legality { .. } => self.quote() == other.quote(),
            Citation::Rule { .. }
            | Citation::ScryfallRuling { .. }
            | Citation::PriorCall { .. }
            | Citation::OracleText { .. } => self.quote().contains(other.quote()),
        }
    }

    /// The same reference with `span` as its quote. Validation uses this to
    /// store the source's own text (see [`quote::locate`](crate::quote::locate));
    /// the reference itself is untouched.
    #[must_use]
    pub fn with_quote(self, span: Quote) -> Self {
        match self {
            Citation::Rule { id, .. } => Citation::Rule { id, quote: span },
            Citation::ScryfallRuling { card, ruling, .. } => Citation::ScryfallRuling {
                card,
                ruling,
                quote: span,
            },
            Citation::PriorCall { id, .. } => Citation::PriorCall { id, quote: span },
            Citation::OracleText { card, face, .. } => Citation::OracleText {
                card,
                face,
                quote: span,
            },
            Citation::Legality { card, .. } => Citation::Legality { card, quote: span },
        }
    }
}

/// Longest prefix of a malformed citation's raw JSON that is kept. It is
/// rendered into the retry prompt and logged, so it is bounded; counted in
/// `char`s, since the model's quotes routinely carry the CR's curly
/// apostrophes and em dashes.
pub const MALFORMED_RAW_CHARS: usize = 300;

/// A citation the model emitted that could not be parsed into a [`Citation`]
/// at all: an unknown `kind`, a missing field, or — the case this was built
/// for — a field that failed its own newtype's validator, such as an empty
/// [`RuleId`](crate::RuleId).
///
/// Such an element used to fail the whole payload at the serde boundary,
/// which surfaced as [`JudgeError::Upstream`](crate::JudgeError::Upstream) —
/// a variant `judge()` does not retry — so one stub citation discarded an
/// otherwise sound answer. Keeping it as data instead makes it an ordinary
/// rejection that the existing single retry can explain to the model.
/// [`Verdict<Validated>`](crate::Verdict) can never hold one: `validate` is
/// the only route to that state and it refuses while any are present.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MalformedCitation {
    /// The element as the model wrote it, as compact JSON: at most
    /// [`MALFORMED_RAW_CHARS`] characters, plus a trailing `…` if it was cut.
    pub raw: String,
    /// The deserialization error, e.g. `RuleId violated the regular expression`.
    pub error: String,
}

impl MalformedCitation {
    /// Record a failed element. `raw` is truncated on a `char` boundary.
    #[must_use]
    pub fn new(raw: &str, error: &str) -> Self {
        let mut kept: String = raw.chars().take(MALFORMED_RAW_CHARS).collect();
        if kept.len() < raw.len() {
            kept.push('…');
        }
        Self {
            raw: kept,
            error: error.to_owned(),
        }
    }
}

impl fmt::Display for MalformedCitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unreadable citation {}: {}", self.raw, self.error)
    }
}

/// Longest quote a [`Citation`]'s `Display` prints, in `char`s, before it is
/// cut with a `…`. Nothing bounds a quote itself: the 200-character limit
/// lives in the synthesis prompt, and the session API takes a verdict from an
/// outside agent, so a rejected citation is model- (or caller-) controlled
/// text that reaches a log line at INFO and the retry notice in the next
/// prompt. Both want a legible identification, not the whole span.
pub const DISPLAY_QUOTE_CHARS: usize = 200;

/// The quote as `Display` shows it: debug-quoted, cut on a `char` boundary,
/// with the `…` inside the quotes so the cut reads as part of the text. The
/// alternate form (`{:#}`) prints it whole, for a record rather than a notice.
fn shown(quote: &str, whole: bool) -> String {
    if whole {
        return format!("{quote:?}");
    }
    let mut kept: String = quote.chars().take(DISPLAY_QUOTE_CHARS).collect();
    if kept.len() < quote.len() {
        kept.push('…');
    }
    format!("{kept:?}")
}

impl fmt::Display for Citation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let whole = f.alternate();
        match self {
            Citation::Rule { id, quote } => {
                write!(f, "rule {id}: {}", shown(quote.as_ref(), whole))
            }
            Citation::ScryfallRuling {
                card,
                ruling,
                quote,
            } => {
                write!(
                    f,
                    "ruling {card}/{ruling}: {}",
                    shown(quote.as_ref(), whole)
                )
            }
            Citation::PriorCall { id, quote } => {
                write!(f, "prior call {id}: {}", shown(quote.as_ref(), whole))
            }
            Citation::OracleText { card, face, quote } => {
                write!(f, "oracle {card}#{face}: {}", shown(quote.as_ref(), whole))
            }
            Citation::Legality { card, quote } => {
                write!(f, "legality {card}: {}", shown(quote.as_ref(), whole))
            }
        }
    }
}

/// How the CR labels an example paragraph, and how every rendering of a rule
/// labels one: the parser writes it into a rule-level body, the material and
/// the `lookup_rules` result print it before a leaf's examples.
pub const EXAMPLE_PREFIX: &str = "Example: ";

/// A CR chunk at rule granularity (e.g. `702.19` with its lettered sub-rules).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleChunk {
    /// Rule id, e.g. `702.19`.
    pub id: RuleId,
    /// Enclosing rule, if this is a sub-rule.
    pub parent_id: Option<RuleId>,
    /// Three-digit subsection this chunk belongs to, e.g. `702`.
    pub subsection: RuleId,
    /// Rule heading, e.g. `Lifelink`.
    pub heading: String,
    /// Rule text. A rule-level row holds its own line and every lettered
    /// sub-rule, with each `Example:` paragraph on its own line directly after
    /// the line it belongs to. A leaf holds its one line.
    pub body: String,
    /// A leaf's own examples, without the `Example:` label. Empty on a
    /// rule-level row, whose examples are in `body` in place (a row loaded by
    /// an older parser may still list them here).
    pub examples: Vec<String>,
    /// CR release this chunk was parsed from.
    pub cr_version: CrVersion,
}

impl Face {
    /// True if `quote` names a span of the Oracle text (not the name), up to
    /// typographic punctuation ([`quote::locate`]).
    #[must_use]
    pub fn contains_quote(&self, quote: &str) -> bool {
        self.locate_quote(quote).is_some()
    }

    /// The Oracle text's own span for `quote` (see [`quote::locate`]).
    #[must_use]
    pub fn locate_quote(&self, quote: &str) -> Option<&str> {
        quote::locate(&self.oracle_text, quote)
    }
}

impl Face {
    /// What the material prints after the name on the face's label line: the
    /// mana cost, type line, printed stats and color indicator it has. One
    /// definition, because [`crate::quotes_face_label`] recognises a quote of
    /// the line by it.
    #[must_use]
    pub fn label_details(&self) -> String {
        let mut out = String::new();
        if !self.mana_cost.is_empty() {
            out.push(' ');
            out.push_str(&self.mana_cost);
        }
        out.push_str(" — ");
        out.push_str(&self.type_line);
        if let Some(stats) = &self.stats {
            out.push_str(" — ");
            out.push_str(&stats.to_string());
        }
        if !self.color_indicator.is_empty() {
            out.push_str(" — ");
            out.push_str(&self.indicator_label());
        }
        out
    }

    /// The color indicator as the label prints it: `color indicator: black`.
    #[must_use]
    pub fn indicator_label(&self) -> String {
        format!("color indicator: {}", self.color_indicator.words())
    }
}

impl Card {
    /// Face `idx` (0-based, in Scryfall face order), if it exists.
    #[must_use]
    pub fn face(&self, idx: u32) -> Option<&Face> {
        usize::try_from(idx).ok().and_then(|i| self.faces.get(i))
    }
}

impl RuleChunk {
    /// The chunk as it is shown: the body, then each listed example on its
    /// own `Example:` line.
    #[must_use]
    pub fn text(&self) -> String {
        let mut s = self.body.clone();
        for e in &self.examples {
            s.push('\n');
            s.push_str(EXAMPLE_PREFIX);
            s.push_str(e);
        }
        s
    }

    /// True if `quote` names a span of the body or of an example, up to
    /// typographic punctuation ([`quote::locate`]).
    #[must_use]
    pub fn contains_quote(&self, quote: &str) -> bool {
        self.locate_quote(quote).is_some()
    }

    /// The body's (or an example's) own span for `quote` (see [`quote::locate`]).
    /// A listed example is shown with its `Example:` label ([`Self::text`]), so
    /// a quote that starts with the label is looked up without it.
    #[must_use]
    pub fn locate_quote(&self, quote: &str) -> Option<&str> {
        let unlabelled = quote.trim_start().strip_prefix(EXAMPLE_PREFIX.trim_end());
        quote::locate(&self.body, quote).or_else(|| {
            self.examples.iter().find_map(|e| {
                quote::locate(e, quote)
                    .or_else(|| unlabelled.and_then(|q| quote::locate(e, q.trim_start())))
            })
        })
    }
}

/// A Scryfall ruling for a card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ruling {
    /// The card the ruling is about.
    pub card: CardId,
    /// Content key, [`ruling_key`] of `published_at` and `text`.
    pub key: RulingKey,
    /// ISO-8601 date as published by Scryfall.
    pub published_at: String,
    /// Ruling text.
    pub text: String,
}

/// A CR glossary entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GlossaryEntry {
    /// Glossary headword.
    pub term: String,
    /// Definition.
    pub text: String,
}

/// A prior rated call, shown to the model as an *example* after CR material.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PriorCall {
    /// Call id.
    pub id: CallId,
    /// The question as asked.
    pub question: String,
    /// The answer given.
    pub answer: String,
    /// Category assigned at the time.
    pub category: Category,
    /// Citations of the answer.
    pub citations: Vec<Citation>,
    /// CR version the call was made under.
    pub cr_version: CrVersion,
    /// Bayesian-smoothed mean rating in `1.0..=3.0`.
    pub rating: f32,
    /// Number of ratings received.
    pub rating_count: u32,
}

/// Hand-written note for a "nightmare" card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardNote {
    /// The card the note is about.
    pub card: CardId,
    /// Markdown note.
    pub note: String,
}

/// One previous question/answer pair in the same thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Qa {
    /// Earlier question.
    pub question: String,
    /// Its answer.
    pub answer: String,
}

/// An incoming question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Discord thread (or channel) id the question arrived in.
    pub thread_id: String,
    /// Message text.
    pub text: String,
}

/// A category guess from the classifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CategoryGuess {
    /// Guessed category.
    pub category: Category,
    /// Classifier confidence.
    pub confidence: Confidence,
}

/// Output of the extraction + classification LLM call (pipeline steps 1 and 3).
///
/// The best category is a required scalar (`primary`), so the model-facing
/// schema *requires* one: an answer with no category is rejected by the API
/// itself rather than patched up after the fact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Extraction {
    /// Candidate card-name spans exactly as written by the user.
    pub card_spans: Vec<String>,
    /// Rules concepts / keywords the fuzzy retrieval legs should see.
    pub concepts: Vec<String>,
    /// The single best-fitting category. Required.
    pub primary: CategoryGuess,
    /// Up to two further categories, best first. Extras beyond two, and any
    /// repeat of `primary`, are ignored by [`Extraction::categories`].
    #[serde(default)]
    pub secondary: Vec<CategoryGuess>,
    /// Which rules body the question falls under.
    pub source: Source,
}

impl Extraction {
    /// Maximum number of secondary categories honoured.
    pub const MAX_SECONDARY: usize = 2;

    /// The best category.
    #[must_use]
    pub fn primary_category(&self) -> Category {
        self.primary.category
    }

    /// `primary` first, then the secondary guesses with duplicates (of the
    /// primary or of an earlier secondary) removed and at most
    /// [`Self::MAX_SECONDARY`] of them kept.
    pub fn categories(&self) -> impl Iterator<Item = &CategoryGuess> {
        let mut seen = vec![self.primary.category];
        std::iter::once(&self.primary).chain(
            self.secondary
                .iter()
                .filter(move |g| {
                    if seen.contains(&g.category) {
                        false
                    } else {
                        seen.push(g.category);
                        true
                    }
                })
                .take(Self::MAX_SECONDARY),
        )
    }
}

/// Why a verdict was rejected for being empty rather than for a bad citation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmptyVerdict {
    /// The answer cites nothing (every verdict draws on the CR / Commander rules).
    NoCitations,
    /// The answer text is shorter than [`crate::verdict::MIN_ANSWER_CHARS`].
    ShortAnswer {
        /// Characters in the trimmed answer.
        chars: usize,
    },
}

impl fmt::Display for EmptyVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EmptyVerdict::NoCitations => write!(f, "the answer had no citations"),
            EmptyVerdict::ShortAnswer { chars } => {
                write!(f, "the answer was empty or too short ({chars} characters)")
            }
        }
    }
}

/// Rule numbers an answer's prose names without citing them: never empty.
///
/// A rule number in the text reads as a reference the reader can check, and
/// the only ones that have been checked are the citations. So the prose may
/// name a rule only if a citation quotes it (or its parent rule, or one of its
/// sub-rules: the same covering the retrieval scoring uses).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UncitedRules(#[schemars(with = "Vec<RuleId>")] NonEmpty<RuleId>);

impl UncitedRules {
    /// The ids, in the order the prose names them.
    #[must_use]
    pub fn new(ids: NonEmpty<RuleId>) -> Self {
        Self(ids)
    }

    /// The ids, in the order the prose names them.
    #[must_use]
    pub fn ids(&self) -> &NonEmpty<RuleId> {
        &self.0
    }
}

#[cfg(test)]
mod uncited_tests {
    use super::*;

    /// `Rejection` is stored by the agent session store, so the tag and the
    /// shape are pinned, and an empty list is an error rather than a value.
    #[test]
    fn an_uncited_rejection_round_trips_and_is_never_empty()
    -> Result<(), Box<dyn std::error::Error>> {
        let r = Rejection::Uncited(UncitedRules::new(NonEmpty::new(RuleId::try_new(
            "605.3b".to_owned(),
        )?)));
        let json = serde_json::to_string(&r)?;
        assert_eq!(json, r#"{"kind":"uncited","detail":["605.3b"]}"#);
        assert_eq!(serde_json::from_str::<Rejection>(&json)?, r);
        assert!(serde_json::from_str::<Rejection>(r#"{"kind":"uncited","detail":[]}"#).is_err());
        Ok(())
    }

    /// Stored like the others, so its shape is pinned too.
    #[test]
    fn a_tool_misuse_rejection_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let r = Rejection::Tool(ToolMisuse::SecondRound {
            ids: vec![RuleId::try_new("613.8".to_owned())?],
        });
        let json = serde_json::to_string(&r)?;
        assert_eq!(
            json,
            r#"{"kind":"tool","detail":{"kind":"second_round","ids":["613.8"]}}"#
        );
        assert_eq!(serde_json::from_str::<Rejection>(&json)?, r);
        let long = "x".repeat(MALFORMED_RAW_CHARS + 50);
        let r = Rejection::Tool(ToolMisuse::unreadable(&long, "bad RuleId"));
        let json = serde_json::to_string(&r)?;
        assert_eq!(serde_json::from_str::<Rejection>(&json)?, r);
        let Rejection::Tool(ToolMisuse::Unreadable { raw, .. }) = r else {
            return Err("not unreadable".into());
        };
        assert_eq!(
            raw.chars().count(),
            MALFORMED_RAW_CHARS + 1,
            "cut, with a …"
        );
        Ok(())
    }
}

impl fmt::Display for UncitedRules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<&str> = self.0.iter().map(AsRef::as_ref).collect();
        write!(f, "the answer names {} without citing it", ids.join(", "))
    }
}

/// A synthesis attempt that broke the `lookup_rules` contract instead of
/// answering. Like a bad citation, it is the model misspeaking rather than a
/// broken adapter, so `judge()` retries it once with a notice saying which
/// rule it broke.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolMisuse {
    /// The model called `lookup_rules` again after its one call was answered
    /// (or tried to call it when no call was allowed). The ids are those of
    /// the refused call, empty when it could not be read.
    SecondRound {
        /// The rule ids the refused call asked for.
        ids: Vec<RuleId>,
    },
    /// The model's one `lookup_rules` call could not be read: an id that is
    /// not a rule id (`CR 702.19b`, `702.19b-d`), a missing field. No rules
    /// were fetched, so the retry may still make its one call.
    Unreadable {
        /// The call's input as compact JSON: at most [`MALFORMED_RAW_CHARS`]
        /// characters, plus a trailing `…` if it was cut.
        raw: String,
        /// The deserialization error.
        error: String,
    },
}

impl ToolMisuse {
    /// An unreadable call. `raw` is truncated as a [`MalformedCitation`]'s
    /// is, and so is `error`: serde's message can repeat the offending value.
    #[must_use]
    pub fn unreadable(raw: &str, error: &str) -> Self {
        let raw = MalformedCitation::new(raw, "").raw;
        let error = MalformedCitation::new(error, "").raw;
        Self::Unreadable { raw, error }
    }
}

impl fmt::Display for ToolMisuse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolMisuse::SecondRound { ids } => {
                let ids: Vec<&str> = ids.iter().map(AsRef::as_ref).collect();
                write!(
                    f,
                    "a second lookup_rules call (ids: {}), after the one allowed",
                    ids.join(", ")
                )
            }
            ToolMisuse::Unreadable { raw, error } => {
                write!(f, "an unreadable lookup_rules call {raw}: {error}")
            }
        }
    }
}

/// What a previous synthesis attempt was rejected for; the synthesizer shows
/// this to the model on the retry. Exhaustive, so a new rejection reason must
/// be rendered before it compiles.
///
/// Adjacently tagged (`{"kind": "bad_citation", "detail": {...}}`): the
/// `BadCitation` payload is a [`Citation`], itself internally tagged on
/// `kind`, and an internal tag here would collide with it (serde writes both
/// and cannot read the result back). Round-tripped by the agent session store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Rejection {
    /// A citation failed validation.
    BadCitation(Citation),
    /// A citation could not be parsed at all.
    Malformed(MalformedCitation),
    /// The verdict was empty (no citations, or no real answer).
    Empty(EmptyVerdict),
    /// The prose names rules that no citation quotes.
    Uncited(UncitedRules),
    /// The attempt misused `lookup_rules` and produced no answer. Only the
    /// model-driven synthesizer produces this; an agent session counts its
    /// lookups itself.
    Tool(ToolMisuse),
    /// The answer text exceeded [`crate::verdict::MAX_ANSWER_CHARS`]. Only an
    /// agent-driven session produces this: the Anthropic path is bounded by
    /// `max_tokens` and the Discord renderer cuts to fit, but an outside
    /// agent's answer is stored whole and rendered into later prompts as a
    /// prior call, so its size is checked before validation.
    Oversized {
        /// Characters in the trimmed answer.
        chars: usize,
    },
}

/// A synthesis attempt that failed validation, as the retry is shown it: why
/// it was rejected, and the answer the model had written when that answer is
/// worth showing back.
///
/// The retry is a fresh conversation, so without the answer the model is told
/// to keep a ruling it can no longer see; the Room failure of 2026-09-10
/// replied to exactly that with a seven-character answer.
///
/// Only [`RejectedAttempt::new`] builds one, and it keeps the answer only when
/// the model could sensibly be asked to keep it: not for an answer rejected
/// as a placeholder or as over-long, and not for one shorter than
/// [`crate::MIN_ANSWER_CHARS`] whatever it was rejected for (an unreadable
/// citation is reported before a short answer is, so `"pending"` beside a stub
/// citation arrives as `Malformed`). An over-long answer is therefore never
/// stored in a session row either.
///
/// Stored by the agent session store. `rejection` is flattened and `answer`
/// defaults to empty, so a session stored before `answer` existed (a bare
/// adjacently tagged [`Rejection`]) still reads back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedAttempt {
    #[serde(flatten)]
    rejection: Rejection,
    #[serde(default)]
    answer: String,
}

impl RejectedAttempt {
    /// Record a rejected attempt; `answer` is kept only when it is worth
    /// showing back (see the type docs).
    #[must_use]
    pub fn new(rejection: Rejection, answer: &str) -> Self {
        let worth_showing = match rejection {
            Rejection::BadCitation(_)
            | Rejection::Malformed(_)
            | Rejection::Uncited(_)
            | Rejection::Empty(EmptyVerdict::NoCitations) => {
                answer.trim().chars().count() >= crate::MIN_ANSWER_CHARS
            }
            // A tool misuse has no answer to show.
            Rejection::Empty(EmptyVerdict::ShortAnswer { .. })
            | Rejection::Oversized { .. }
            | Rejection::Tool(_) => false,
        };
        let answer = if worth_showing {
            answer.to_owned()
        } else {
            String::new()
        };
        Self { rejection, answer }
    }

    /// Why the attempt was rejected.
    #[must_use]
    pub fn rejection(&self) -> &Rejection {
        &self.rejection
    }

    /// The rejected answer to show back, if there is one worth showing.
    #[must_use]
    pub fn answer(&self) -> Option<&str> {
        let a = self.answer.trim();
        (!a.is_empty()).then_some(a)
    }
}

impl fmt::Display for RejectedAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.rejection.fmt(f)
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rejection::BadCitation(c) => write!(f, "bad citation {c}"),
            Rejection::Malformed(m) => write!(f, "{m}"),
            Rejection::Empty(e) => write!(f, "{e}"),
            Rejection::Uncited(u) => write!(f, "{u}"),
            Rejection::Tool(t) => write!(f, "{t}"),
            Rejection::Oversized { chars } => {
                write!(f, "answer is {chars} characters, over the limit")
            }
        }
    }
}

/// Everything the synthesizer sees. Citations are validated against this.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Context {
    /// Resolved cards.
    pub cards: Vec<Card>,
    /// CR chunks (category map + BM25 + vector + tool round).
    pub rules: Vec<RuleChunk>,
    /// Scryfall rulings for the cards.
    pub rulings: Vec<Ruling>,
    /// Glossary entries for terms in the Oracle text.
    pub glossary: Vec<GlossaryEntry>,
    /// Prior rated calls, examples only.
    pub prior: Vec<PriorCall>,
    /// Nightmare-card notes.
    pub notes: Vec<CardNote>,
    /// Whether the material shows each card's color identity: only for a
    /// question classified as about Commander, format legality or colors and
    /// color identity, which are the ones it decides anything in.
    #[serde(default)]
    pub show_color_identity: bool,
    /// The cards' format legality, loaded only for a question classified as
    /// about it, so every other question's material is unchanged.
    #[serde(default)]
    pub legality: Vec<crate::CardLegality>,
    /// Last N Q&A in the same thread. Empty for a reply, whose context is
    /// its chain.
    pub history: Vec<Qa>,
    /// The chain a reply continues, when the question is a reply
    /// ([`crate::reply`]): shown to the model with its citations, which the
    /// verdict inherits where this material still supports them.
    #[serde(default)]
    pub reply: Option<crate::ReplyTo>,
    /// Ids of the chunks appended by the synthesizer's `lookup_rules` round;
    /// the retry after a `BadCitation` renders these regardless of its budget.
    #[serde(default)]
    pub tool_round: Vec<RuleId>,
}

impl Context {
    /// Add chunks returned by the `lookup_rules` tool round, skipping ids already present.
    pub fn extend_rules(&mut self, chunks: impl IntoIterator<Item = RuleChunk>) {
        for c in chunks {
            if !self.rules.iter().any(|r| r.id == c.id) {
                self.rules.push(c);
            }
        }
    }

    /// Put `chunks` first among the rules, ahead of what retrieval ranked:
    /// the rules a reply's chain cites, which the synthesis budget then
    /// shows before it cuts anything. A chunk already held moves to the
    /// front.
    pub fn lead_rules(&mut self, chunks: Vec<RuleChunk>) {
        self.rules.retain(|r| !chunks.iter().any(|c| c.id == r.id));
        let mut led: Vec<RuleChunk> = Vec::with_capacity(chunks.len() + self.rules.len());
        for c in chunks {
            if !led.iter().any(|l| l.id == c.id) {
                led.push(c);
            }
        }
        led.append(&mut self.rules);
        self.rules = led;
    }

    /// The citations of the chain a reply continues that this material
    /// still supports, oldest call first: what the reply's verdict inherits.
    /// A citation whose rule was reworded, whose ruling is gone or whose
    /// card text changed since is not inherited. Empty for a question that
    /// replies to nothing.
    #[must_use]
    pub fn inherited(&self) -> Vec<&Citation> {
        self.inherited_by_call()
            .into_iter()
            .map(|(_, c)| c)
            .collect()
    }

    /// [`Self::inherited`], each citation with the call of the chain that
    /// made it.
    #[must_use]
    pub fn inherited_by_call(&self) -> Vec<(CallId, &Citation)> {
        self.reply
            .iter()
            .flat_map(crate::ReplyTo::cited)
            .filter(|(_, c)| crate::citation_supported(c, self))
            .collect()
    }

    /// The CR version of the retrieved rule chunks (authoritative for a verdict).
    /// `None` only if Context holds no CR chunks at all.
    #[must_use]
    pub fn cr_version(&self) -> Option<&CrVersion> {
        self.rules.first().map(|r| &r.cr_version)
    }

    /// The rule chunk with this exact id, if present.
    #[must_use]
    pub fn rule(&self, id: &RuleId) -> Option<&RuleChunk> {
        self.rules.iter().find(|r| &r.id == id)
    }

    /// The card with this oracle id, if present.
    #[must_use]
    pub fn card(&self, id: CardId) -> Option<&Card> {
        self.cards.iter().find(|c| c.id == id)
    }

    /// The Scryfall ruling of `card` with this key, if present.
    #[must_use]
    pub fn ruling(&self, card: CardId, key: &RulingKey) -> Option<&Ruling> {
        self.rulings
            .iter()
            .find(|r| r.card == card && &r.key == key)
    }

    /// The format legality of `card`, if it was loaded.
    #[must_use]
    pub fn legality(&self, card: CardId) -> Option<&crate::CardLegality> {
        self.legality.iter().find(|l| l.card == card)
    }

    /// The prior call with this id, if present.
    #[must_use]
    pub fn prior_call(&self, id: CallId) -> Option<&PriorCall> {
        self.prior.iter().find(|p| p.id == id)
    }
}

/// A rating's verdict, stored as 1 (incorrect) or 3 (correct): the ends of
/// the scale the crowd's mean is taken on, whose prior is the 2 between
/// them (D10). Ratings had a Partially correct there before 3.0, whose
/// migration made each one Incorrect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Score {
    /// The answer was wrong.
    Incorrect = 1,
    /// The answer was right.
    Correct = 3,
}

impl Score {
    /// The verdict a stored `ratings.score` is, `None` for a number that
    /// is neither.
    #[must_use]
    pub const fn stored(score: i16) -> Option<Self> {
        match score {
            1 => Some(Self::Incorrect),
            3 => Some(Self::Correct),
            _ => None,
        }
    }

    /// The number it is stored as.
    #[must_use]
    pub const fn as_stored(self) -> i16 {
        self as i16
    }

    /// Bayesian-smoothed mean: prior 2.0 with weight 3 (ARCHITECTURE.md §4).
    #[must_use]
    pub fn smoothed_mean(scores: &[Score]) -> f32 {
        const PRIOR: f32 = 2.0;
        const WEIGHT: f32 = 3.0;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a vote count, far below f32's 2^24 exact range"
        )]
        let n = scores.len() as f32;
        let sum: f32 = scores.iter().map(|s| f32::from(*s as u8)).sum();
        (PRIOR * WEIGHT + sum) / (WEIGHT + n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruling_key_round_trips_and_rejects_bad_text() {
        let k = ruling_key("2019-10-04", "Stomp can target a player.");
        let shown = k.to_string();
        assert_eq!(shown.len(), 16);
        assert!(
            shown
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_eq!(shown.parse::<RulingKey>(), Ok(k));
        assert_eq!(
            serde_json::from_str::<RulingKey>(&format!("\" {shown} \"")).ok(),
            Some(k),
            "whitespace is trimmed like the model's other ids"
        );
        assert_eq!(serde_json::to_string(&k).ok(), Some(format!("\"{shown}\"")));
        for bad in [
            "",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789ABCDEF",
            "0123456789abcdeg",
        ] {
            assert!(bad.parse::<RulingKey>().is_err(), "{bad:?}");
        }
        // Same text on another date is another ruling; same inputs are the same key.
        assert_ne!(ruling_key("2019-10-05", "Stomp can target a player."), k);
        assert_eq!(ruling_key("2019-10-04", "Stomp can target a player."), k);
    }

    #[test]
    fn rule_id_accepts_ascii_forms() {
        for ok in ["702", "702.19", "702.19b", "704.5aa", " 613 "] {
            assert!(RuleId::try_new(ok.to_owned()).is_ok(), "{ok}");
        }
    }

    #[test]
    fn rule_id_and_cr_version_reject_non_ascii_digits() {
        assert!(RuleId::try_new("٧٠٢".to_owned()).is_err());
        assert!(RuleId::try_new("٧٠٢.١٩".to_owned()).is_err());
        assert!(RuleId::try_new("70".to_owned()).is_err());
        assert!(RuleId::try_new("702.19B".to_owned()).is_err());
        assert!(RuleId::try_new("704.5aaa".to_owned()).is_err());
        assert!(CrVersion::try_new("٢٠٢٥٠٨٠١".to_owned()).is_err());
        assert!(CrVersion::try_new("2025080".to_owned()).is_err());
        assert!(CrVersion::try_new("20250801".to_owned()).is_ok());
    }

    #[test]
    fn schemas_carry_no_pattern() {
        for s in [
            schemars::schema_for!(RuleId).to_value(),
            schemars::schema_for!(CrVersion).to_value(),
        ] {
            assert!(s.get("pattern").is_none(), "{s}");
            assert_eq!(s.get("type").and_then(|t| t.as_str()), Some("string"));
        }
    }

    #[test]
    fn citation_displays_for_humans() -> Result<(), Box<dyn std::error::Error>> {
        let c = Citation::Rule {
            id: RuleId::try_new("702.19b".to_owned())?,
            quote: Quote::try_new("quote")?,
        };
        assert_eq!(c.to_string(), "rule 702.19b: \"quote\"");
        let o = Citation::OracleText {
            card: CardId::new(Uuid::from_u128(7)),
            face: 1,
            quote: Quote::try_new("q")?,
        };
        assert_eq!(
            o.to_string(),
            "oracle 00000000-0000-0000-0000-000000000007#1: \"q\""
        );
        assert_eq!(o.quote(), "q");
        // Serde tag is consistent with the other variants.
        let v = serde_json::to_value(&o)?;
        assert_eq!(v.get("kind").and_then(|k| k.as_str()), Some("oracle_text"));
        assert_eq!(v.get("face").and_then(serde_json::Value::as_u64), Some(1));
        Ok(())
    }

    #[test]
    fn every_citation_variant_asks_for_its_kind_first() {
        let schema = schemars::schema_for!(Citation);
        let variants: Vec<Vec<&str>> = ["oneOf", "anyOf"]
            .iter()
            .filter_map(|c| schema.get(*c).and_then(Value::as_array))
            .flatten()
            .filter_map(|v| v.get("properties").and_then(Value::as_object))
            .map(|p| p.keys().map(String::as_str).collect())
            .collect();
        assert_eq!(
            variants,
            [
                vec!["kind", "id", "quote"],
                vec!["kind", "card", "ruling", "quote"],
                vec!["kind", "id", "quote"],
                vec!["kind", "card", "face", "quote"],
                vec!["kind", "card", "quote"],
            ]
        );
    }

    fn guess(category: Category) -> CategoryGuess {
        CategoryGuess {
            category,
            confidence: Confidence::Low,
        }
    }

    /// Agent sessions stored before `RejectedAttempt` hold a bare `Rejection`;
    /// they must still load, with no answer to quote back.
    #[test]
    fn a_rejected_attempt_reads_a_bare_stored_rejection() -> Result<(), Box<dyn std::error::Error>>
    {
        let bare = serde_json::json!({"kind": "empty", "detail": "no_citations"});
        let old: RejectedAttempt = serde_json::from_value(bare)?;
        assert_eq!(
            old,
            RejectedAttempt::new(Rejection::Empty(EmptyVerdict::NoCitations), "")
        );
        assert_eq!(old.answer(), None);
        let answer = "Yes: the trample creature assigns lethal damage first.";
        let new = RejectedAttempt::new(
            Rejection::BadCitation(Citation::Rule {
                id: RuleId::try_new("702.19b".to_owned())?,
                quote: Quote::try_new("q")?,
            }),
            answer,
        );
        assert_eq!(new.answer(), Some(answer));
        let json = serde_json::to_value(&new)?;
        assert_eq!(
            json.get("kind").and_then(|k| k.as_str()),
            Some("bad_citation")
        );
        assert_eq!(serde_json::from_value::<RejectedAttempt>(json)?, new);
        Ok(())
    }

    /// Only an answer the model could be asked to keep is kept.
    #[test]
    fn a_rejected_attempt_keeps_only_an_answer_worth_showing()
    -> Result<(), Box<dyn std::error::Error>> {
        let real = "Yes: the trample creature assigns lethal damage first.";
        let stub = || MalformedCitation::new(r#"{"id":""}"#, "bad RuleId");
        assert_eq!(
            RejectedAttempt::new(Rejection::Malformed(stub()), real).answer(),
            Some(real)
        );
        assert_eq!(
            RejectedAttempt::new(Rejection::Empty(EmptyVerdict::NoCitations), real).answer(),
            Some(real)
        );
        // A placeholder beside a stub citation arrives as Malformed, and is still not shown.
        assert_eq!(
            RejectedAttempt::new(Rejection::Malformed(stub()), "pending").answer(),
            None
        );
        assert_eq!(
            RejectedAttempt::new(
                Rejection::Empty(EmptyVerdict::ShortAnswer { chars: 7 }),
                real
            )
            .answer(),
            None
        );
        let huge = "x".repeat(9000);
        let oversized = RejectedAttempt::new(Rejection::Oversized { chars: 9000 }, &huge);
        assert_eq!(oversized.answer(), None);
        assert!(
            serde_json::to_string(&oversized)?.len() < 100,
            "an over-long answer is not stored"
        );
        Ok(())
    }

    #[test]
    fn categories_dedupe_and_cap_secondary() {
        let e = Extraction {
            card_spans: vec![],
            concepts: vec![],
            primary: guess(Category::Layers),
            secondary: vec![
                guess(Category::Layers),
                guess(Category::Combat),
                guess(Category::Combat),
                guess(Category::Zones),
                guess(Category::Targeting),
            ],
            source: Source::Cr,
        };
        let cats: Vec<Category> = e.categories().map(|g| g.category).collect();
        assert_eq!(
            cats,
            vec![Category::Layers, Category::Combat, Category::Zones]
        );
        assert_eq!(e.primary_category(), Category::Layers);
    }

    #[test]
    fn extraction_schema_requires_primary_and_secondary_is_optional()
    -> Result<(), serde_json::Error> {
        let s = schemars::schema_for!(Extraction).to_value();
        let required: Vec<&str> = s
            .get("required")
            .and_then(|r| r.as_array())
            .map_or_default(|a| a.iter().filter_map(|x| x.as_str()).collect());
        assert!(required.contains(&"primary"), "{s}");
        assert!(!required.contains(&"secondary"), "{s}");
        let e: Result<Extraction, _> =
            serde_json::from_str(r#"{"card_spans":[],"concepts":[],"source":"cr"}"#);
        assert!(e.is_err(), "no primary must not deserialize");
        let e: Extraction = serde_json::from_str(
            r#"{"card_spans":[],"concepts":[],"primary":{"category":"layers","confidence":"high"},"source":"cr"}"#,
        )?;
        assert_eq!(e.categories().count(), 1);
        Ok(())
    }

    #[test]
    fn smoothed_mean_uses_prior() {
        assert!((Score::smoothed_mean(&[]) - 2.0).abs() < f32::EPSILON);
        let m = Score::smoothed_mean(&[Score::Correct; 3]);
        assert!((m - 2.5).abs() < 1e-6, "{m}");
    }
}

/// A call that failed for a reason the operator needs (see
/// [`crate::JudgeError::is_operator_failure`]), with what the model sent, for
/// `CallStore::record_failure`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedCall {
    /// Where it came from: the interface, the asker (`/forget` anonymizes the
    /// row by their id) and whether it was private.
    pub origin: crate::Origin,
    /// The thread the question was asked in.
    pub thread_id: String,
    /// The question as the pipeline got it.
    pub question: String,
    /// The error, in full.
    pub error: String,
    /// Why the first synthesis attempt was rejected, if it was.
    pub first_rejection: Option<String>,
    /// The answer text of each synthesis attempt that returned one, in order.
    pub attempts: Vec<String>,
}

/// What `/forget` removed ([`crate::CallStore::forget_user`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// Ratings deleted, with their comments.
    pub ratings: u64,
    /// Their feedback-queue items deleted (the operator's notes on them
    /// included).
    pub feedback: u64,
    /// Failed calls anonymized: user id, question, error and attempt text removed.
    pub failures: u64,
    /// Calls anonymized: id and username removed (and, on a private call,
    /// the question and answer).
    pub calls: u64,
}
