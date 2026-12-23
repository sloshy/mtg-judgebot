//! Hand-written "nightmare card" notes: YAML (`Card Name: markdown note`) -> `card_notes`.
//!
//! The table is the built-in copy with the operator's changes over it
//! ([`super::lists`]), replaced wholesale. Names are resolved
//! case-insensitively ([`super::lists::CardNames`], so old and face names
//! work); unresolved names are reported as warnings and skipped.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::lists::{self, CardNames, Changes, Curated, List, Resolved, Warnings};

/// Parse the notes file: a flat mapping of card name to note text.
///
/// # Errors
/// If the text is not a YAML mapping of string to string.
pub(crate) fn parse_notes_yaml(text: &str) -> Result<Vec<(String, String)>> {
    let map: BTreeMap<String, String> = serde_yaml_ng::from_str(text)
        .context("notes: expected a flat `Card Name: note` mapping")?;
    Ok(map
        .into_iter()
        .filter_map(|(name, note)| {
            let (name, note) = (name.trim().to_owned(), note.trim().to_owned());
            if name.is_empty() || note.is_empty() {
                tracing::warn!(name, "notes: ignoring empty card name or note");
                return None;
            }
            Some((name, note))
        })
        .collect())
}

/// `data/notes.yaml` as of this build (see [`super::aliases::BUILTIN`]).
pub const BUILTIN: &str = include_str!("../../../../data/notes.yaml");

/// Earlier releases' built-in copies (see [`super::aliases::LEGACY`]).
pub const LEGACY: &[&str] = &[include_str!("../../../../data/legacy/notes-v1.2.0.yaml")];

/// A `card_notes` row: the card and its note.
pub(super) type Row = (Uuid, String);

/// The notes on hard cards ([`List::Notes`]).
pub(super) struct Notes;

impl Curated for Notes {
    const LIST: List = List::Notes;
    type Row = Row;

    /// A change is matched to the note it replaces by card, not by spelling:
    /// an operator may name a card by a printed or face name the built-in
    /// copy does not use. One whose name does not resolve therefore changes
    /// nothing: there is no telling which note it meant.
    async fn compose(
        pool: &PgPool,
        base: &str,
        changes: &Changes,
        warnings: Warnings,
    ) -> Result<Resolved<Row>> {
        let base = parse_notes_yaml(base)?;
        let names = base.iter().map(|(name, _)| name.as_str());
        let names = names.chain(changes.iter().map(|(name, _)| name));
        let cards = CardNames::find(pool, names).await?;
        let mut unresolved = Vec::new();
        let mut notes: BTreeMap<Uuid, String> = BTreeMap::new();
        for (name, note) in base {
            match cards.one(Self::LIST, &name, warnings) {
                Some(id) => {
                    notes.entry(id).or_insert(note);
                }
                None => unresolved.push(name),
            }
        }
        let mut seen: BTreeSet<Uuid> = BTreeSet::new();
        for (name, change) in changes.iter() {
            let Some(id) = cards.one(Self::LIST, name, warnings) else {
                unresolved.push(name.to_owned());
                continue;
            };
            if !seen.insert(id) {
                if warnings == Warnings::Log {
                    tracing::warn!(
                        name,
                        "notes: another of your changes names the same card; the first wins"
                    );
                }
                continue;
            }
            let before = match change {
                Some(note) => notes.insert(id, note.to_owned()),
                None => notes.remove(&id),
            };
            warnings.change(Self::LIST, name, change, before.as_deref());
        }
        Ok(Resolved {
            rows: notes.into_iter().collect(),
            unresolved,
        })
    }

    async fn loaded(pool: &PgPool) -> Result<BTreeSet<Row>> {
        let rows: Vec<Row> = sqlx::query_as("SELECT oracle_id, note FROM card_notes")
            .fetch_all(pool)
            .await
            .context("reading card_notes")?;
        Ok(rows.into_iter().collect())
    }

    async fn described(pool: &PgPool, rows: &BTreeSet<Row>) -> Result<BTreeMap<String, String>> {
        let names = lists::card_names(pool, rows.iter().map(|(id, _)| *id)).await?;
        Ok(rows
            .iter()
            .filter_map(|(id, note)| Some((names.get(id)?.clone(), note.clone())))
            .collect())
    }

    async fn replace(tx: &mut PgConnection, rows: &[Row]) -> Result<()> {
        sqlx::query!("DELETE FROM card_notes")
            .execute(&mut *tx)
            .await
            .context("clearing card_notes")?;
        if !rows.is_empty() {
            let mut qb: QueryBuilder<Postgres> =
                QueryBuilder::new("INSERT INTO card_notes (oracle_id, note) ");
            qb.push_values(rows, |mut b, (id, note)| {
                b.push_bind(id).push_bind(note);
            });
            qb.build()
                .execute(&mut *tx)
                .await
                .context("inserting card_notes")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_notes_yaml;

    #[test]
    fn parses_mapping_and_drops_empties() -> anyhow::Result<()> {
        let pairs = parse_notes_yaml("Blood Moon: |\n  Layer 4.\n\"\": x\nHumility: ''\n")?;
        assert_eq!(
            pairs,
            vec![("Blood Moon".to_owned(), "Layer 4.".to_owned())]
        );
        assert!(parse_notes_yaml("- list").is_err());
        Ok(())
    }
}
