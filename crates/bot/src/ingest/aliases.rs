//! Hand-curated nickname loader: YAML (`alias: Card Name`) -> `card_aliases`
//! (lowercased). The table is the built-in copy with the operator's changes
//! over it ([`super::lists`]), replaced wholesale. Names are resolved
//! case-insensitively ([`super::lists::CardNames`]); unresolved names are reported and skipped.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{
    lists::{self, CardNames, Changes, Curated, List, Resolved, Warnings},
    scryfall::BATCH,
};

/// `data/aliases.yaml` as of this build. The list is a few kilobytes of repo
/// data, so the binary carries it: a first load needs no checkout, and the
/// image needs no `data/` directory.
pub const BUILTIN: &str = include_str!("../../../../data/aliases.yaml");

/// Earlier releases' built-in copies ([`super::lists::List::legacy`]). A
/// change to the list's rows appends the text it replaces.
pub const LEGACY: &[&str] = &[include_str!("../../../../data/legacy/aliases-v1.2.0.yaml")];

/// A `card_aliases` row: the lowercased alias and its card.
pub(super) type Row = (String, Uuid);

/// Parse a flat YAML mapping (`alias: Card Name`). Returns `(alias_lowercased,
/// canonical_name)` pairs sorted by alias; entries with an empty alias or name
/// are reported and dropped.
///
/// # Errors
/// If the text is not a YAML mapping of string to string.
pub(crate) fn parse_alias_yaml(text: &str) -> Result<Vec<(String, String)>> {
    let map: BTreeMap<String, String> = serde_yaml_ng::from_str(text)
        .context("aliases: expected a flat `alias: Card Name` mapping")?;
    Ok(map
        .into_iter()
        .filter_map(|(k, v)| {
            let (alias, name) = (k.trim().to_lowercase(), v.trim().to_owned());
            if alias.is_empty() || name.is_empty() {
                tracing::warn!(alias = k, name = v, "aliases: ignoring empty alias or name");
                return None;
            }
            Some((alias, name))
        })
        .collect())
}

/// The nickname list ([`List::Aliases`]).
pub(super) struct Aliases;

impl Curated for Aliases {
    const LIST: List = List::Aliases;
    type Row = Row;

    /// A name is looked up among card names first and face names only when no
    /// card has it, so a card's own name wins over the same name on another
    /// card's face (Lightning Bolt, and the Lightning Bolt face of an
    /// Emeritus). A name that means several cards at the level it is found
    /// (Un-cards share names across variants) is left unresolved rather than
    /// given to whichever row the database returned first.
    ///
    /// A change whose card does not resolve leaves its alias out: the
    /// built-in entry it replaces is not what the operator asked for.
    async fn compose(
        pool: &PgPool,
        base: &str,
        changes: &Changes,
        warnings: Warnings,
    ) -> Result<Resolved<Row>> {
        let mut wanted: BTreeMap<String, String> = BTreeMap::new();
        for (alias, name) in parse_alias_yaml(base)? {
            wanted.entry(alias).or_insert(name);
        }
        for (alias, change) in changes.iter() {
            let before = match change {
                Some(name) => wanted.insert(alias.to_owned(), name.to_owned()),
                None => wanted.remove(alias),
            };
            warnings.change(Self::LIST, alias, change, before.as_deref());
        }
        let cards = CardNames::find(pool, wanted.values()).await?;
        let (mut rows, mut unresolved) = (Vec::new(), Vec::new());
        for (alias, name) in wanted {
            match cards.one(Self::LIST, &name, warnings) {
                Some(id) => rows.push((alias, id)),
                None => unresolved.push(name),
            }
        }
        Ok(Resolved { rows, unresolved })
    }

    async fn loaded(pool: &PgPool) -> Result<BTreeSet<Row>> {
        let rows: Vec<Row> = sqlx::query_as("SELECT alias, oracle_id FROM card_aliases")
            .fetch_all(pool)
            .await
            .context("reading card_aliases")?;
        Ok(rows.into_iter().collect())
    }

    async fn described(pool: &PgPool, rows: &BTreeSet<Row>) -> Result<BTreeMap<String, String>> {
        let names = lists::card_names(pool, rows.iter().map(|(_, id)| *id)).await?;
        Ok(rows
            .iter()
            .filter_map(|(alias, id)| Some((alias.clone(), names.get(id)?.clone())))
            .collect())
    }

    async fn replace(tx: &mut PgConnection, rows: &[Row]) -> Result<()> {
        sqlx::query!("DELETE FROM card_aliases")
            .execute(&mut *tx)
            .await
            .context("clearing card_aliases")?;
        for chunk in rows.chunks(BATCH) {
            let mut qb: QueryBuilder<Postgres> =
                QueryBuilder::new("INSERT INTO card_aliases (alias, oracle_id) ");
            qb.push_values(chunk, |mut b, (alias, id)| {
                b.push_bind(alias).push_bind(id);
            });
            qb.build()
                .execute(&mut *tx)
                .await
                .context("inserting card_aliases")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{Aliases, Changes, Curated as _, Warnings, parse_alias_yaml};

    #[test]
    fn alias_yaml_parses_quotes_and_comments() -> anyhow::Result<()> {
        let text = "# nicknames\n---\nBob: Dark Confidant\n\"Jace TMS\": 'Jace, the Mind Sculptor'  # comment\nurborg: Urborg, Tomb of Yawgmoth # note\n\"\": Nothing\n";
        let pairs = parse_alias_yaml(text)?;
        assert_eq!(
            pairs,
            vec![
                ("bob".to_owned(), "Dark Confidant".to_owned()),
                ("jace tms".to_owned(), "Jace, the Mind Sculptor".to_owned()),
                ("urborg".to_owned(), "Urborg, Tomb of Yawgmoth".to_owned()),
            ]
        );
        assert!(parse_alias_yaml("- not\n- a mapping\n").is_err());
        Ok(())
    }

    /// A card's own name beats a face of another card; a name several
    /// cards share is unresolved, never given to one of them; a face name
    /// alone resolves to its card.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn a_shared_name_is_ambiguous_and_a_card_name_beats_a_face(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let card = async |name: &str, faces: &[&str]| -> anyhow::Result<Uuid> {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO cards (oracle_id, name, layout) VALUES ($1, $2, 'normal')")
                .bind(id)
                .bind(name)
                .execute(&pool)
                .await?;
            for (idx, face) in (0_i16..).zip(faces) {
                sqlx::query(
                    "INSERT INTO card_faces (oracle_id, face_idx, name) VALUES ($1, $2, $3)",
                )
                .bind(id)
                .bind(idx)
                .bind(face)
                .execute(&pool)
                .await?;
            }
            Ok(id)
        };
        let bolt = card("Lightning Bolt", &["Lightning Bolt"]).await?;
        let emeritus = card(
            "Emeritus of Conflict // Lightning Bolt",
            &["Emeritus of Conflict", "Lightning Bolt"],
        )
        .await?;
        card("Sly Spy", &["Sly Spy"]).await?;
        card("Sly Spy", &["Sly Spy"]).await?;
        let r = Aliases::compose(
            &pool,
            "bolt: Lightning Bolt\nspy: Sly Spy\nemeritus: Emeritus of Conflict\n",
            &Changes::default(),
            Warnings::Quiet,
        )
        .await?;
        let mut rows = r.rows;
        rows.sort();
        let mut want = vec![("bolt".to_owned(), bolt), ("emeritus".to_owned(), emeritus)];
        want.sort();
        assert_eq!(rows, want);
        assert_eq!(r.unresolved, vec!["Sly Spy".to_owned()]);
        Ok(())
    }
}
