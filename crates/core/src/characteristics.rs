//! A face's printed characteristics beyond its text: its size, loyalty or
//! defense, and colors.

use std::collections::BTreeSet;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One of the five colors (CR 105.1), in the order the CR lists them.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum Color {
    /// White.
    #[serde(rename = "W")]
    White,
    /// Blue.
    #[serde(rename = "U")]
    Blue,
    /// Black.
    #[serde(rename = "B")]
    Black,
    /// Red.
    #[serde(rename = "R")]
    Red,
    /// Green.
    #[serde(rename = "G")]
    Green,
}

impl Color {
    /// Scryfall's letter for a color; `None` for anything else.
    #[must_use]
    pub fn from_letter(letter: &str) -> Option<Self> {
        Some(match letter {
            "W" => Self::White,
            "U" => Self::Blue,
            "B" => Self::Black,
            "R" => Self::Red,
            "G" => Self::Green,
            _ => return None,
        })
    }

    /// Scryfall's letter for it.
    #[must_use]
    pub const fn letter(self) -> &'static str {
        match self {
            Self::White => "W",
            Self::Blue => "U",
            Self::Black => "B",
            Self::Red => "R",
            Self::Green => "G",
        }
    }

    /// The word the rules use for it.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::White => "white",
            Self::Blue => "blue",
            Self::Black => "black",
            Self::Red => "red",
            Self::Green => "green",
        }
    }
}

/// A set of colors, in the CR's order. Empty is colorless for a color
/// identity, and "has none" for a color indicator.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Colors(BTreeSet<Color>);

impl Colors {
    /// Whether there is no color in it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The colors, in the CR's order.
    pub fn iter(&self) -> impl Iterator<Item = Color> + '_ {
        self.0.iter().copied()
    }

    /// As words: `white, blue`; empty for no color.
    #[must_use]
    pub fn words(&self) -> String {
        self.iter().map(Color::word).collect::<Vec<_>>().join(", ")
    }

    /// As mana symbols: `{W}{U}`; empty for no color.
    #[must_use]
    pub fn symbols(&self) -> String {
        self.iter().fold(String::new(), |mut out, c| {
            out.push('{');
            out.push_str(c.letter());
            out.push('}');
            out
        })
    }
}

impl FromIterator<Color> for Colors {
    fn from_iter<I: IntoIterator<Item = Color>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// The number box a face is printed with. A face has at most one kind, and a
/// size always has both halves. The values are text, as printed: `*`, `1+*`
/// and `X` are values too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Stats {
    /// A creature's, Vehicle's or Spacecraft's printed power and toughness.
    Size {
        /// Printed power.
        power: String,
        /// Printed toughness.
        toughness: String,
    },
    /// A planeswalker's printed (starting) loyalty.
    Loyalty {
        /// Printed loyalty.
        loyalty: String,
    },
    /// A battle's printed (starting) defense.
    Defense {
        /// Printed defense.
        defense: String,
    },
}

/// Printed values that no face has: half a size, or two kinds at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a face has power and toughness, or loyalty, or defense, never a mix or half a size")]
pub struct MixedStats;

impl Stats {
    /// The one kind a face's four optional values make, or `None` for a face
    /// with no number box.
    ///
    /// # Errors
    /// [`MixedStats`] when they make no single kind.
    pub fn from_parts(
        power: Option<String>,
        toughness: Option<String>,
        loyalty: Option<String>,
        defense: Option<String>,
    ) -> Result<Option<Self>, MixedStats> {
        Ok(Some(match (power, toughness, loyalty, defense) {
            (None, None, None, None) => return Ok(None),
            (Some(power), Some(toughness), None, None) => Self::Size { power, toughness },
            (None, None, Some(loyalty), None) => Self::Loyalty { loyalty },
            (None, None, None, Some(defense)) => Self::Defense { defense },
            _ => return Err(MixedStats),
        }))
    }
}

/// `2/3`, `loyalty 5`, `defense 3`.
impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size { power, toughness } => write!(f, "{power}/{toughness}"),
            Self::Loyalty { loyalty } => write!(f, "loyalty {loyalty}"),
            Self::Defense { defense } => write!(f, "defense {defense}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_face_has_one_kind_of_stats_or_none() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(Stats::from_parts(None, None, None, None), Ok(None));
        let shown = |p, t, l, d| Stats::from_parts(p, t, l, d).map(|x| x.map(|x| x.to_string()));
        assert_eq!(shown(s("*"), s("1+*"), None, None), Ok(s("*/1+*")));
        assert_eq!(shown(None, None, s("X"), None), Ok(s("loyalty X")));
        assert_eq!(shown(None, None, None, s("3")), Ok(s("defense 3")));
        for (p, t, l, d) in [
            (s("1"), None, None, None),
            (None, s("1"), None, None),
            (s("1"), s("1"), s("3"), None),
            (None, None, s("3"), s("3")),
        ] {
            assert_eq!(Stats::from_parts(p, t, l, d), Err(MixedStats));
        }
    }

    #[test]
    fn colors_are_a_set_in_the_rules_order() -> Result<(), serde_json::Error> {
        let c: Colors = ["G", "B", "W", "B"]
            .into_iter()
            .filter_map(Color::from_letter)
            .collect();
        assert_eq!(c.words(), "white, black, green");
        assert_eq!(c.symbols(), "{W}{B}{G}");
        let json = serde_json::to_string(&c)?;
        assert_eq!(json, r#"["W","B","G"]"#);
        assert_eq!(serde_json::from_str::<Colors>(&json)?, c);
        assert!(Colors::default().is_empty() && Color::from_letter("C").is_none());
        Ok(())
    }
}
