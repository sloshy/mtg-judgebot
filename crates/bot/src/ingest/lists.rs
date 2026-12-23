//! The curated lists ([`super::aliases`], [`super::notes`]) and how an
//! operator's changes to one live beside its built-in copy (D52).
//!
//! A list's table is never edited. It is always built ([`Curated::compose`])
//! from the copy of `data/*.yaml` in this binary with the operator's
//! [`Changes`] over it, which `curated_changes` holds. So an upgrade may add,
//! correct or drop any built-in entry, and what the operator said about a
//! name still wins.
//!
//! [`load`] is the one writer. It stores the changes, the table and the
//! list's `curated_lists` row in one transaction, and does nothing when the
//! table already holds what it would write. The refresh runs it with the
//! changes on record, which also fills in a name whose card arrived later.
//!
//! # Lists from before the changes were kept apart
//!
//! A list with no `curated_lists` row was loaded by a 2.x release from a
//! whole file, or before any record existed. Its next load converts it
//! ([`convert`]): a row that this binary's copy or an earlier release's
//! ([`List::legacy`]) loads is ours, and any other row becomes a change. A
//! built-in entry the table lacks comes back, named in the log: whether it
//! was removed on purpose or is only newer than the list cannot be told.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{
    RefreshLease,
    aliases::{self, Aliases},
    notes::{self, Notes},
    runs::Outcome,
};

/// A curated list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// Card nicknames, `card_aliases`.
    Aliases,
    /// Notes on hard cards, `card_notes`.
    Notes,
}

impl List {
    /// The name stored in `curated_lists.list` and `curated_changes.list`,
    /// and the `judgebot ingest` command that loads it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aliases => "aliases",
            Self::Notes => "notes",
        }
    }

    /// The copy of `data/*.yaml` this binary was built with.
    #[must_use]
    pub const fn builtin(self) -> &'static str {
        match self {
            Self::Aliases => aliases::BUILTIN,
            Self::Notes => notes::BUILTIN,
        }
    }

    /// Built-in copies of earlier releases (`data/legacy/`). A change to a
    /// list's rows appends the text it replaces here, so that converting a
    /// 2.x list does not take that release's entries for the operator's.
    #[must_use]
    pub const fn legacy(self) -> &'static [&'static str] {
        match self {
            Self::Aliases => aliases::LEGACY,
            Self::Notes => notes::LEGACY,
        }
    }
}

/// An operator's changes to one list: a name and what it means to them, or
/// `None` where they turned the built-in entry off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Changes(BTreeMap<String, Option<String>>);

impl Changes {
    /// Read an operator's file: the built-in file's flat mapping, where
    /// `null` turns an entry off. A file with no entries is no changes.
    ///
    /// # Errors
    /// If the text is not such a mapping, a name or value is blank, or a
    /// name is there twice (aliases ignore case).
    pub fn parse(list: List, text: &str) -> Result<Self> {
        let name = list.name();
        let read: Option<Entries> = serde_yaml_ng::from_str(text).with_context(|| {
            format!(
                "{name}: expected a flat mapping of name to text, or to null to turn a \
                     built-in entry off"
            )
        })?;
        let mut changes = BTreeMap::new();
        for (raw, value) in read.map_or_default(|e| e.0) {
            let key = match list {
                List::Aliases => raw.trim().to_lowercase(),
                List::Notes => raw.trim().to_owned(),
            };
            let value = value.map(|v| v.trim().to_owned());
            anyhow::ensure!(!key.is_empty(), "{name}: an entry has a blank name");
            anyhow::ensure!(
                value.as_deref() != Some(""),
                "{name}: {key:?} has a blank value; write null to turn a built-in entry off"
            );
            anyhow::ensure!(
                changes.insert(key.clone(), value).is_none(),
                "{name}: {key:?} is in the file twice"
            );
        }
        Ok(Self(changes))
    }

    /// The changes as a file [`Self::parse`] reads back.
    ///
    /// # Errors
    /// If they cannot be written as YAML.
    pub fn to_yaml(&self) -> Result<String> {
        serde_yaml_ng::to_string(self).context("writing the changes as YAML")
    }

    /// Each name and what the operator made of it.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_deref()))
    }

    /// The number of entries changed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the list is the built-in copy as it is.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A mapping's entries as written: a map would keep the last of two equal
/// names and say nothing.
struct Entries(Vec<(String, Option<String>)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Entries;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a mapping")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Entries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        d.deserialize_map(Visitor)
    }
}

/// What a load does about the operator's changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Keep the ones on record.
    Keep,
    /// These replace them all.
    Replace(Changes),
}

/// Whether composing a list logs what the operator should look at. A load
/// does; the comparison every refresh makes does not, or every run would
/// repeat the same warnings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Warnings {
    /// Log each one.
    Log,
    /// Count them only.
    Quiet,
}

impl Warnings {
    /// Say so when a change changes nothing: `before` is the built-in value
    /// it was applied to.
    pub(super) fn change(self, list: List, name: &str, change: Option<&str>, before: Option<&str>) {
        if self == Self::Quiet {
            return;
        }
        let list = list.name();
        match (change, before) {
            (None, None) => tracing::warn!(
                list,
                name,
                "{list}: turned off, but the built-in list has no such entry"
            ),
            (Some(now), Some(before)) if now == before => tracing::info!(
                list,
                name,
                "{list}: the same as the built-in entry; leave it out of your file to get \
                 updates to it"
            ),
            _ => {}
        }
    }
}

/// What a list's YAML and changes come to against today's cards.
#[derive(Debug)]
pub(super) struct Resolved<R> {
    /// The table rows.
    pub rows: Vec<R>,
    /// Card names that resolved to no card, or to several.
    pub unresolved: Vec<String>,
}

/// One list's table and its rules for building it.
pub(super) trait Curated {
    /// Which list.
    const LIST: List;
    /// A row of its table.
    type Row: Ord + Clone;

    /// The rows of YAML `base` with `changes` over it, unwritten.
    async fn compose(
        pool: &PgPool,
        base: &str,
        changes: &Changes,
        warnings: Warnings,
    ) -> Result<Resolved<Self::Row>>;

    /// What the table holds now.
    async fn loaded(pool: &PgPool) -> Result<BTreeSet<Self::Row>>;

    /// `rows` as the list's file would write them: name to value.
    async fn described(
        pool: &PgPool,
        rows: &BTreeSet<Self::Row>,
    ) -> Result<BTreeMap<String, String>>;

    /// Replace the table's contents, inside the caller's transaction.
    async fn replace(tx: &mut PgConnection, rows: &[Self::Row]) -> Result<()>;
}

/// The cards a set of names means today. A name is looked up among current
/// card names, then face names, then every name printed, and the first of
/// those that has it decides. The last keeps an operator's entry working
/// after its card is renamed: `printed_names` still has the old name.
pub(super) struct CardNames([BTreeMap<String, BTreeSet<Uuid>>; 3]);

impl CardNames {
    /// Look `names` up, ignoring case.
    pub(super) async fn find(
        pool: &PgPool,
        names: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self> {
        let wanted: BTreeSet<String> = names
            .into_iter()
            .map(|n| n.as_ref().to_lowercase())
            .collect();
        let wanted: Vec<String> = wanted.into_iter().collect();
        let by_name = async |sql: &'static str| -> Result<BTreeMap<String, BTreeSet<Uuid>>> {
            let rows: Vec<(String, Uuid)> = sqlx::query_as(sql)
                .bind(&wanted)
                .fetch_all(pool)
                .await
                .context("resolving a curated list's card names")?;
            let mut by_name: BTreeMap<String, BTreeSet<Uuid>> = BTreeMap::new();
            for (name, id) in rows {
                by_name.entry(name).or_default().insert(id);
            }
            Ok(by_name)
        };
        Ok(Self([
            by_name("SELECT lower(name), oracle_id FROM cards WHERE lower(name) = ANY($1)").await?,
            by_name("SELECT lower(name), oracle_id FROM card_faces WHERE lower(name) = ANY($1)")
                .await?,
            by_name(
                "SELECT lower(printed_name), oracle_id FROM printed_names \
                 WHERE lower(printed_name) = ANY($1)",
            )
            .await?,
        ]))
    }

    /// The one card `name` means; `None` for no card, or for several.
    pub(super) fn one(&self, list: List, name: &str, warnings: Warnings) -> Option<Uuid> {
        let key = name.to_lowercase();
        let ids = self.0.iter().find_map(|names| names.get(&key))?;
        if ids.len() > 1 {
            if warnings == Warnings::Log {
                let list = list.name();
                tracing::warn!(
                    name,
                    candidates = ids.len(),
                    "{list}: card name is ambiguous; use the full name"
                );
            }
            return None;
        }
        ids.first().copied()
    }
}

/// The current name of each card in `ids`.
pub(super) async fn card_names(
    pool: &PgPool,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<BTreeMap<Uuid, String>> {
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT oracle_id, name FROM cards WHERE oracle_id = ANY($1)")
            .bind(&ids)
            .fetch_all(pool)
            .await
            .context("reading the names of a curated list's cards")?;
    Ok(rows.into_iter().collect())
}

/// What a load wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loaded {
    /// Rows in the table after it.
    pub rows: usize,
    /// Entries whose card name resolved to no card, or to several.
    pub unresolved: usize,
    /// The operator's changes in it.
    pub changes: usize,
}

/// What became of one list, as the run record stores it. A 2.x run's record
/// may also say `adopted` or `kept`; nothing reads those back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ListOutcome {
    /// The table held what it should already.
    Current,
    /// Built again: an upgrade, the operator or the cards changed it.
    Reloaded(Loaded),
    /// A list from before the changes were kept apart (module docs).
    Converted(Loaded),
    /// The list could not be read, compared or loaded (or was not reached:
    /// its lease was lost).
    Failed {
        /// The error and its causes (`{:#}`).
        error: String,
    },
}

/// What the `lists` step did, per list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// `card_aliases`.
    pub aliases: ListOutcome,
    /// `card_notes`.
    pub notes: ListOutcome,
}

impl Summary {
    /// The step's outcome from each list's: `Ok` when both are, else failed
    /// with both lists' outcomes kept beside the errors.
    #[must_use]
    pub fn outcome(aliases: Result<ListOutcome>, notes: Result<ListOutcome>) -> Outcome<Self> {
        let mut errors = Vec::new();
        let mut each = |list: List, r: Result<ListOutcome>| {
            r.unwrap_or_else(|e| {
                let error = format!("{e:#}");
                errors.push(format!("{}: {error}", list.name()));
                ListOutcome::Failed { error }
            })
        };
        let summary = Self {
            aliases: each(List::Aliases, aliases),
            notes: each(List::Notes, notes),
        };
        if errors.is_empty() {
            Outcome::Ok { summary }
        } else {
            Outcome::Failed {
                error: errors.join("; "),
                summary: Some(summary),
            }
        }
    }
}

/// The operator's changes to `list`; `None` when it has not been loaded by a
/// release that keeps them apart, so what is the operator's is not known.
///
/// # Errors
/// On a database failure.
pub async fn changes(pool: &PgPool, list: List) -> Result<Option<Changes>> {
    let name = list.name();
    let known = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM curated_lists WHERE list = $1) AS "any!""#,
        name
    )
    .fetch_one(pool)
    .await
    .with_context(|| format!("reading the {name} record"))?;
    if !known {
        return Ok(None);
    }
    let rows = sqlx::query!(
        "SELECT name, value FROM curated_changes WHERE list = $1",
        name
    )
    .fetch_all(pool)
    .await
    .with_context(|| format!("reading the changes to {name}"))?;
    Ok(Some(Changes(
        rows.into_iter().map(|r| (r.name, r.value)).collect(),
    )))
}

/// Store `changes` as `list`'s and mark the list as built from them, inside
/// the load's transaction.
async fn record(tx: &mut PgConnection, list: List, changes: &Changes) -> Result<()> {
    let name = list.name();
    sqlx::query!("DELETE FROM curated_changes WHERE list = $1", name)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("clearing the changes to {name}"))?;
    for (key, value) in changes.iter() {
        sqlx::query!(
            "INSERT INTO curated_changes (list, name, value) VALUES ($1, $2, $3)",
            name,
            key,
            value
        )
        .execute(&mut *tx)
        .await
        .with_context(|| format!("storing the change to {name} {key:?}"))?;
    }
    sqlx::query!(
        "INSERT INTO curated_lists (list) VALUES ($1)
         ON CONFLICT (list) DO UPDATE SET loaded_at = now()",
        name
    )
    .execute(&mut *tx)
    .await
    .with_context(|| format!("recording the {name} load"))?;
    Ok(())
}

/// The operator's changes in a table no release recorded them for (module
/// docs).
async fn convert<L: Curated>(pool: &PgPool, table: &BTreeSet<L::Row>) -> Result<Changes> {
    let none = Changes::default();
    let now: BTreeSet<L::Row> = L::compose(pool, L::LIST.builtin(), &none, Warnings::Quiet)
        .await?
        .rows
        .into_iter()
        .collect();
    let mut ours = now.clone();
    for copy in L::LIST.legacy() {
        ours.extend(L::compose(pool, copy, &none, Warnings::Quiet).await?.rows);
    }
    let theirs = L::described(pool, &table.difference(&ours).cloned().collect()).await?;
    // An empty table is a first load: nothing is converted or coming back.
    if !table.is_empty() {
        let list = L::LIST.name();
        let held = L::described(pool, table).await?;
        let restored: Vec<String> = L::described(pool, &now)
            .await?
            .into_keys()
            .filter(|name| !held.contains_key(name))
            .collect();
        tracing::info!(
            list,
            changes = ?theirs.keys().collect::<Vec<_>>(),
            "{list}: converted; entries no built-in copy has are now your changes to it \
             (`judgebot ingest {list} --changes` prints them)"
        );
        if !restored.is_empty() {
            tracing::warn!(
                list,
                names = ?restored,
                "{list}: built-in entries your list did not have were added; to turn one off, \
                 load a file of your changes with `name: null` in it"
            );
        }
    }
    Ok(Changes(
        theirs.into_iter().map(|(k, v)| (k, Some(v))).collect(),
    ))
}

/// Build `list`'s table from this binary's copy and the operator's changes,
/// as `edit` leaves them.
///
/// # Errors
/// On a database failure, or when there is something to write and no cards
/// are loaded to resolve it against.
pub async fn load(lease: &mut RefreshLease, list: List, edit: Edit) -> Result<ListOutcome> {
    match list {
        List::Aliases => load_as::<Aliases>(lease, edit).await,
        List::Notes => load_as::<Notes>(lease, edit).await,
    }
}

async fn load_as<L: Curated>(lease: &mut RefreshLease, edit: Edit) -> Result<ListOutcome> {
    let pool = lease.pool();
    let list = L::LIST.name();
    let builtin = L::LIST.builtin();
    let stored = changes(pool, L::LIST).await?;
    let table = L::loaded(pool).await?;
    // A first load finds an empty table, and has nothing to convert.
    let converting = stored.is_none() && edit == Edit::Keep && !table.is_empty();
    let replacing = matches!(edit, Edit::Replace(_));
    let wanted = match (edit, &stored) {
        (Edit::Replace(changes), _) => changes,
        (Edit::Keep, Some(changes)) => changes.clone(),
        (Edit::Keep, None) => {
            ensure_cards(pool, L::LIST).await?;
            convert::<L>(pool, &table).await?
        }
    };
    // An operator who loads a file is told what is wrong with it every time.
    if !replacing && stored.as_ref() == Some(&wanted) {
        let quiet = L::compose(pool, builtin, &wanted, Warnings::Quiet).await?;
        if quiet.rows.into_iter().collect::<BTreeSet<_>>() == table {
            return Ok(ListOutcome::Current);
        }
    }
    ensure_cards(pool, L::LIST).await?;
    let resolved = L::compose(pool, builtin, &wanted, Warnings::Log).await?;
    let mut tx = pool.begin().await?;
    L::replace(&mut tx, &resolved.rows).await?;
    record(&mut tx, L::LIST, &wanted).await?;
    tx.commit().await?;
    let loaded = Loaded {
        rows: resolved.rows.len(),
        unresolved: resolved.unresolved.len(),
        changes: wanted.len(),
    };
    tracing::info!(
        list,
        rows = loaded.rows,
        unresolved = loaded.unresolved,
        changes = loaded.changes,
        "{list}: loaded the built-in list with your changes over it"
    );
    if !resolved.unresolved.is_empty() {
        tracing::warn!(
            list,
            names = ?resolved.unresolved,
            "{list}: unresolved card names (run `judgebot ingest cards` first?)"
        );
    }
    Ok(if converting {
        ListOutcome::Converted(loaded)
    } else {
        ListOutcome::Reloaded(loaded)
    })
}

/// The `lists` step of the refresh: each list brought up to this binary's
/// copy with the operator's changes over it. Both lists are tried; a failure
/// in either fails the step, naming the list, with the other's outcome kept
/// ([`Summary::outcome`]).
pub async fn refresh(lease: &mut RefreshLease) -> Outcome<Summary> {
    let aliases = load(lease, List::Aliases, Edit::Keep).await;
    let notes = load(lease, List::Notes, Edit::Keep).await;
    Summary::outcome(aliases, notes)
}

/// Fails when no cards are loaded: the lists resolve against them, so a load
/// now would write none of its rows.
async fn ensure_cards(pool: &PgPool, list: List) -> Result<()> {
    let any: bool = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM cards) AS "any!""#)
        .fetch_one(pool)
        .await
        .context("counting cards")?;
    anyhow::ensure!(
        any,
        "no cards are loaded, and the {} list resolves against them (`judgebot ingest cards`)",
        list.name()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ingest::lease;

    /// The step's summary, or the error naming what failed.
    fn ok(outcome: Outcome<Summary>) -> Result<Summary> {
        match outcome {
            Outcome::Ok { summary } => Ok(summary),
            Outcome::Failed { error, .. } => anyhow::bail!(error),
            Outcome::Skipped { reason } => anyhow::bail!("skipped: {reason}"),
        }
    }

    fn edit(list: List, text: &str) -> Result<Edit> {
        Ok(Edit::Replace(Changes::parse(list, text)?))
    }

    #[test]
    fn changes_parse_and_print_back() -> Result<()> {
        let text = "Bobby: Dark Confidant\nbolt: null\nsnap:\n";
        let changes = Changes::parse(List::Aliases, text)?;
        assert_eq!(
            changes.iter().collect::<Vec<_>>(),
            vec![
                ("bobby", Some("Dark Confidant")),
                ("bolt", None),
                ("snap", None)
            ]
        );
        assert_eq!(Changes::parse(List::Aliases, &changes.to_yaml()?)?, changes);
        for none in ["", "# only a comment\n", "{}\n"] {
            assert!(Changes::parse(List::Aliases, none)?.is_empty(), "{none:?}");
        }
        assert!(Changes::parse(List::Notes, &Changes::default().to_yaml()?)?.is_empty());
        for bad in [
            "bolt: ''\n",
            "'': X\n",
            "Bolt: X\nbolt: null\n",
            "bolt: X\nbolt: null\n",
            "- bolt\n",
        ] {
            assert!(Changes::parse(List::Aliases, bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    /// Every earlier copy still parses: a conversion composes it.
    #[test]
    fn the_legacy_copies_parse() -> Result<()> {
        for text in List::Aliases.legacy() {
            assert!(!aliases::parse_alias_yaml(text)?.is_empty());
        }
        for text in List::Notes.legacy() {
            assert!(!notes::parse_notes_yaml(text)?.is_empty());
        }
        Ok(())
    }

    /// The stored shape of the step's summary (see [`super::super::runs`]).
    #[test]
    fn the_summary_shape_is_pinned() -> Result<()> {
        let loaded = Loaded {
            rows: 54,
            unresolved: 1,
            changes: 2,
        };
        let summary = Summary {
            aliases: ListOutcome::Reloaded(loaded),
            notes: ListOutcome::Converted(loaded),
        };
        let value = serde_json::to_value(&summary)?;
        assert_eq!(
            value,
            json!({"aliases": {"action": "reloaded", "rows": 54, "unresolved": 1, "changes": 2},
                   "notes": {"action": "converted", "rows": 54, "unresolved": 1, "changes": 2}})
        );
        assert_eq!(serde_json::from_value::<Summary>(value)?, summary);
        Ok(())
    }

    /// One list failing fails the step, with the other's outcome kept.
    #[test]
    fn a_failed_list_fails_the_step_and_keeps_the_other() -> Result<()> {
        let outcome = Summary::outcome(
            Ok(ListOutcome::Current),
            Err(anyhow::anyhow!("boom").context("counting cards")),
        );
        assert_eq!(
            serde_json::to_value(&outcome)?,
            json!({"outcome": "failed", "error": "notes: counting cards: boom",
                   "summary": {"aliases": {"action": "current"},
                               "notes": {"action": "failed", "error": "counting cards: boom"}}})
        );
        assert!(matches!(
            Summary::outcome(Ok(ListOutcome::Current), Ok(ListOutcome::Current)),
            Outcome::Ok { .. }
        ));
        Ok(())
    }

    async fn card(pool: &PgPool, name: &str) -> Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO cards (oracle_id, name, layout) VALUES ($1, $2, 'normal')")
            .bind(id)
            .bind(name)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO printed_names (printed_name, oracle_id) VALUES ($1, $2)")
            .bind(name.to_lowercase())
            .bind(id)
            .execute(pool)
            .await?;
        Ok(id)
    }

    async fn aliases_now(pool: &PgPool) -> Result<BTreeMap<String, Uuid>> {
        Ok(Aliases::loaded(pool).await?.into_iter().collect())
    }

    async fn notes_now(pool: &PgPool) -> Result<BTreeMap<Uuid, String>> {
        Ok(Notes::loaded(pool).await?.into_iter().collect())
    }

    /// The operator's entries win, the rest of the built-in list is there,
    /// and a refresh keeps both; a file with no entries leaves the built-in
    /// copy.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn changes_go_over_the_built_in_list_and_survive_a_refresh(pool: PgPool) -> Result<()> {
        let bob = card(&pool, "Dark Confidant").await?;
        let snap = card(&pool, "Snapcaster Mage").await?;
        let mut held = lease(&pool, "lists-test").await?;
        let theirs = edit(
            List::Aliases,
            "bobby: Dark Confidant\nsnap: Dark Confidant\nsnappy: null\n",
        )?;
        load(&mut held, List::Aliases, theirs).await?;
        let check = async || -> Result<()> {
            let now = aliases_now(&pool).await?;
            assert_eq!(now.get("bobby"), Some(&bob), "added");
            assert_eq!(now.get("snap"), Some(&bob), "pointed elsewhere");
            assert_eq!(now.get("snappy"), None, "turned off");
            assert_eq!(now.get("snapcaster"), Some(&snap), "built in");
            Ok(())
        };
        check().await?;
        ok(refresh(&mut held).await)?;
        let again = ok(refresh(&mut held).await)?;
        assert_eq!(again.aliases, ListOutcome::Current);
        assert_eq!(again.notes, ListOutcome::Current);
        check().await?;

        // What an older binary's table looks like: it lacks an entry that is
        // built in now, and has one that no longer is.
        sqlx::query("DELETE FROM card_aliases WHERE alias = 'snapcaster'")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO card_aliases (alias, oracle_id) VALUES ('dropped', $1)")
            .bind(bob)
            .execute(&pool)
            .await?;
        assert!(matches!(
            ok(refresh(&mut held).await)?.aliases,
            ListOutcome::Reloaded(Loaded { changes: 3, .. })
        ));
        check().await?;
        assert!(!aliases_now(&pool).await?.contains_key("dropped"));

        // A card a built-in alias names arrives.
        let goyf = card(&pool, "Tarmogoyf").await?;
        ok(refresh(&mut held).await)?;
        assert_eq!(aliases_now(&pool).await?.get("goyf"), Some(&goyf));

        load(&mut held, List::Aliases, edit(List::Aliases, "{}")?).await?;
        let now = aliases_now(&pool).await?;
        assert_eq!(now.get("snap"), Some(&snap));
        assert!(now.contains_key("snappy") && !now.contains_key("bobby"));
        held.release().await;
        Ok(())
    }

    /// A change whose card does not resolve leaves the name out rather than
    /// falling back to the built-in entry it replaces.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn an_unresolved_change_does_not_fall_back(pool: PgPool) -> Result<()> {
        card(&pool, "Dark Confidant").await?;
        let mut held = lease(&pool, "lists-test").await?;
        let theirs = edit(List::Aliases, "bob: No Such Card\n")?;
        load(&mut held, List::Aliases, theirs).await?;
        let now = aliases_now(&pool).await?;
        assert!(!now.contains_key("bob") && now.contains_key("confidant"));
        held.release().await;
        Ok(())
    }

    /// A card renamed since the operator named it is still found, by the name
    /// it was printed under.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn a_change_survives_its_card_being_renamed(pool: PgPool) -> Result<()> {
        let bob = card(&pool, "Dark Confidant").await?;
        let mut held = lease(&pool, "lists-test").await?;
        let theirs = edit(List::Aliases, "bobby: Dark Confidant\n")?;
        load(&mut held, List::Aliases, theirs).await?;
        sqlx::query("UPDATE cards SET name = 'Shadowy Confidant'")
            .execute(&pool)
            .await?;
        ok(refresh(&mut held).await)?;
        assert_eq!(aliases_now(&pool).await?.get("bobby"), Some(&bob));
        held.release().await;
        Ok(())
    }

    /// A note is changed by card, whatever name the operator uses for it.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn a_note_is_changed_by_card(pool: PgPool) -> Result<()> {
        let moon = card(&pool, "Blood Moon").await?;
        let humility = card(&pool, "Humility").await?;
        sqlx::query("INSERT INTO printed_names (printed_name, oracle_id) VALUES ('old moon', $1)")
            .bind(moon)
            .execute(&pool)
            .await?;
        let mut held = lease(&pool, "lists-test").await?;
        let theirs = edit(List::Notes, "Old Moon: theirs\nhumility: null\n")?;
        load(&mut held, List::Notes, theirs).await?;
        let now = notes_now(&pool).await?;
        assert_eq!(now.get(&moon).map(String::as_str), Some("theirs"));
        assert!(!now.contains_key(&humility));
        held.release().await;
        Ok(())
    }

    /// A 2.x list is converted once: rows any built-in copy has are ours,
    /// the others are the operator's, and what the list lacked is added.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn an_unrecorded_list_is_converted(pool: PgPool) -> Result<()> {
        let bob = card(&pool, "Dark Confidant").await?;
        let snap = card(&pool, "Snapcaster Mage").await?;
        let moon = card(&pool, "Blood Moon").await?;
        for (alias, id) in [("bob", bob), ("bobby", bob), ("snap", bob)] {
            sqlx::query("INSERT INTO card_aliases (alias, oracle_id) VALUES ($1, $2)")
                .bind(alias)
                .bind(id)
                .execute(&pool)
                .await?;
        }
        sqlx::query("INSERT INTO card_notes (oracle_id, note) VALUES ($1, 'theirs')")
            .bind(moon)
            .execute(&pool)
            .await?;
        assert_eq!(changes(&pool, List::Aliases).await?, None);
        let mut held = lease(&pool, "lists-test").await?;
        let summary = ok(refresh(&mut held).await)?;
        assert!(
            matches!(
                summary,
                Summary {
                    aliases: ListOutcome::Converted(Loaded { changes: 2, .. }),
                    notes: ListOutcome::Converted(Loaded { changes: 1, .. })
                }
            ),
            "{summary:?}"
        );
        assert_eq!(
            changes(&pool, List::Aliases).await?,
            Some(Changes::parse(
                List::Aliases,
                "bobby: Dark Confidant\nsnap: Dark Confidant\n"
            )?)
        );
        let now = aliases_now(&pool).await?;
        assert_eq!(now.get("snap"), Some(&bob));
        assert_eq!(now.get("snappy"), Some(&snap), "added");
        assert_eq!(
            notes_now(&pool).await?.get(&moon).map(String::as_str),
            Some("theirs")
        );
        assert_eq!(ok(refresh(&mut held).await)?.aliases, ListOutcome::Current);
        held.release().await;
        Ok(())
    }

    /// A first load is a load, not a conversion; with no cards it is
    /// refused, and nothing is recorded.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn a_first_load_needs_cards(pool: PgPool) -> Result<()> {
        let mut held = lease(&pool, "lists-test").await?;
        for wanted in [Edit::Keep, edit(List::Aliases, "bobby: Dark Confidant\n")?] {
            let err = load(&mut held, List::Aliases, wanted)
                .await
                .err()
                .map(|e| format!("{e:#}"));
            assert!(
                err.as_deref()
                    .is_some_and(|e| e.contains("no cards are loaded")),
                "{err:?}"
            );
        }
        assert_eq!(changes(&pool, List::Aliases).await?, None);
        card(&pool, "Dark Confidant").await?;
        assert!(matches!(
            load(&mut held, List::Aliases, Edit::Keep).await?,
            ListOutcome::Reloaded(Loaded { changes: 0, .. })
        ));
        held.release().await;
        Ok(())
    }

    /// The table, the changes and the record are written together or not at
    /// all.
    #[sqlx::test(migrations = "../bot/migrations")]
    async fn a_failed_load_changes_nothing(pool: PgPool) -> Result<()> {
        card(&pool, "Dark Confidant").await?;
        let mut held = lease(&pool, "lists-test").await?;
        load(&mut held, List::Aliases, Edit::Keep).await?;
        let before = aliases_now(&pool).await?;
        sqlx::query("ALTER TABLE curated_changes ADD CONSTRAINT no_bobby CHECK (name <> 'bobby')")
            .execute(&pool)
            .await?;
        let theirs = edit(List::Aliases, "bob: null\nbobby: Dark Confidant\n")?;
        assert!(load(&mut held, List::Aliases, theirs).await.is_err());
        assert_eq!(aliases_now(&pool).await?, before);
        assert_eq!(
            changes(&pool, List::Aliases).await?,
            Some(Changes::default())
        );
        held.release().await;
        Ok(())
    }
}
