//! The feedback queue (#27, D38, D50) and the sweep of web raters'
//! addresses.
//!
//! Every rating given with a comment, Correct or Incorrect, from Discord or
//! the web, opens an item in `feedback_queue`, keyed on the rating. The
//! operator works it from the admin page, `judge-cli` and the admin MCP
//! tools: [`list`] the items, by tag when they like, [`show`] one with the
//! call's full material, [`retag`] it, and [`close`] it as resolved or
//! dismissed with a note. A rater who replaces their comment reopens the
//! item; one who re-rates without a comment drops an item nobody has written
//! on, and leaves one with a note or a "fixed by" in place (`db::calls`).
//!
//! A comment's tags ([`judge_core::FeedbackTag`]) sort the queue. An item
//! whose comment is tagged spam, harassment or junk is left out of the list
//! unless the filter asks for it.
//!
//! A web rating keeps the address and user agent it came from for
//! [`IpDays`] (`FEEDBACK_IP_DAYS`, default 90): [`sweep`] clears both on
//! older ratings and keeps the feedback. It runs on every rating written and
//! as the refresh's `sweep` step, so an idle instance still clears them.

use std::num::NonZeroU16;

use judge_core::{Close, FeedbackTag, JudgeError, QueueStatus, RaterKind, TaggedBy, Tags};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

pub use crate::feed::Cursor;
use crate::{
    admin::CallDetail,
    db::{bad_row, upstream},
    feed::{Asked, Names},
};

/// `FEEDBACK_IP_DAYS`: how long a web rating keeps its address and user agent.
pub const IP_DAYS_ENV: &str = "FEEDBACK_IP_DAYS";
/// [`IP_DAYS_ENV`]'s default.
pub const DEFAULT_IP_DAYS: u16 = 90;
/// The longest window the variable takes: ten years.
pub const MAX_IP_DAYS: u16 = 3650;
/// Items per page of the queue.
pub const PAGE_SIZE: usize = 50;
/// Characters of a question shown in a queue row.
const QUESTION_CHARS: usize = 200;

/// How many days a web rating keeps its address and user agent: 1 to
/// [`MAX_IP_DAYS`], [`DEFAULT_IP_DAYS`] when unset. There is no "keep
/// forever".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpDays(NonZeroU16);

impl Default for IpDays {
    fn default() -> Self {
        Self(NonZeroU16::new(DEFAULT_IP_DAYS).unwrap_or(NonZeroU16::MIN))
    }
}

impl IpDays {
    /// `days` if it is in range.
    #[must_use]
    pub const fn new(days: u16) -> Option<Self> {
        match NonZeroU16::new(days) {
            Some(d) if days <= MAX_IP_DAYS => Some(Self(d)),
            _ => None,
        }
    }

    /// Parse `FEEDBACK_IP_DAYS`: blank is the default.
    ///
    /// # Errors
    /// The value, when it is not a whole number from 1 to [`MAX_IP_DAYS`].
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(v) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(Self::default());
        };
        v.parse::<u16>()
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| v.to_owned())
    }

    /// The window this process's environment sets. `Config::load` refuses a
    /// bad value at startup, so a process that got this far has none; one
    /// that did not load a `Config` is told, and gets the default.
    #[must_use]
    pub fn from_env() -> Self {
        Self::parse(judge_llm::env::process(IP_DAYS_ENV).as_deref()).unwrap_or_else(|value| {
            tracing::warn!(
                %value,
                "{IP_DAYS_ENV} is not a whole number of days from 1 to {MAX_IP_DAYS}; using {DEFAULT_IP_DAYS}"
            );
            Self::default()
        })
    }

    /// The number of days.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

/// Clear the address and user agent of every rating written more than
/// `days` ago, keeping the rating and its comment. Returns how many ratings
/// it cleared. A row another writer holds is skipped, never waited for: two
/// ratings written at once each sweep, and neither can deadlock the other;
/// what one skips, the next sweep clears.
///
/// # Errors
/// The database.
pub async fn sweep<'e>(e: impl PgExecutor<'e>, days: IpDays) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query!(
        r#"
        UPDATE ratings SET ip = NULL, user_agent = NULL
        WHERE (call_id, user_id) IN (
            SELECT call_id, user_id FROM ratings
            WHERE (ip IS NOT NULL OR user_agent IS NOT NULL)
              AND ts < now() - make_interval(days => $1)
            FOR UPDATE SKIP LOCKED
        )
        "#,
        i32::from(days.get()),
    )
    .execute(e)
    .await?
    .rows_affected())
}

/// What a sweep cleared. Stored in a refresh run's record (`ingest::runs`),
/// so its field names are a stored shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Swept {
    /// The window it applied, in days.
    pub days: u16,
    /// Ratings whose address and user agent it cleared.
    pub ratings: u64,
}

/// A score as the admin surfaces name it.
pub(crate) fn score_id(score: i16) -> Result<&'static str, JudgeError> {
    match score {
        1 => Ok("incorrect"),
        3 => Ok("correct"),
        n => Err(bad_row(format!("ratings.score {n}"))),
    }
}

/// The tags a stored `ratings.tags` holds, none for a comment not tagged
/// yet.
///
/// # Errors
/// `Upstream`, for a tag this build does not know.
pub(crate) fn stored_tags(tags: Option<&[String]>) -> Result<Vec<FeedbackTag>, JudgeError> {
    tags.unwrap_or_default()
        .iter()
        .map(|t| stored(t, "ratings.tags", FeedbackTag::parse))
        .collect()
}

/// The ids of the tags the queue leaves out unless asked.
fn unwanted_ids() -> Vec<String> {
    FeedbackTag::UNWANTED
        .iter()
        .map(|t| t.id().to_owned())
        .collect()
}

fn stored<T>(raw: &str, column: &str, parse: impl Fn(&str) -> Option<T>) -> Result<T, JudgeError> {
    parse(raw).ok_or_else(|| bad_row(format!("{column} {raw:?}")))
}

/// Which items a page of the queue holds. Every field but `unwanted`
/// narrows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueFilter {
    /// Only items in this state.
    pub status: Option<QueueStatus>,
    /// Only items whose comment has this tag.
    pub tag: Option<FeedbackTag>,
    /// Also the items tagged spam, harassment or junk, which a page
    /// otherwise leaves out, whatever else they are tagged. Naming one of
    /// the three as `tag` asks for them too.
    pub unwanted: bool,
    /// Only items on calls asked through this interface.
    pub asked: Option<Asked>,
    /// Only items from this kind of rater.
    pub rater: Option<RaterKind>,
}

/// One queue item: the rating and its comment, the operator's state, and
/// enough of the call to recognise it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueueItem {
    /// The item.
    pub id: Uuid,
    /// The call it is about.
    pub call: Uuid,
    /// Where it stands.
    pub status: QueueStatus,
    /// When it was opened, or last reopened by a replaced comment, RFC 3339 UTC.
    pub opened_at: String,
    /// When it was resolved or dismissed.
    pub resolved_at: Option<String>,
    /// The operator's note.
    pub note: Option<String>,
    /// What fixed it.
    pub fixed_by: Option<String>,
    /// The rating as it stands now: `incorrect` or `correct`.
    pub score: String,
    /// What the rater wrote. `None` once they re-rated without a comment
    /// (an item with the operator's note stays), and on a rating from
    /// before 3.0 that chose a category and wrote nothing.
    pub comment: Option<String>,
    /// When the comment was written or last changed, RFC 3339 UTC to the
    /// microsecond: which comment this is. Pass it back when tagging, so
    /// tags meant for these words are not put on others ([`retag`]).
    pub commented_at: Option<String>,
    /// What the comment is filed under; empty until it is tagged.
    pub tags: Vec<FeedbackTag>,
    /// Who tagged it: the model, the operator, or (a rating from before
    /// 3.0) the rater. `None` until it is tagged.
    pub tagged_by: Option<TaggedBy>,
    /// A Discord user or a web session.
    pub rater_kind: RaterKind,
    /// The rater: a Discord user id, or `web:<session uuid>`.
    pub rater: String,
    /// The name a web rater gave.
    pub rater_name: Option<String>,
    /// Whether the rater held the judge role.
    pub judge: bool,
    /// The address a web rating came from, until the sweep clears it.
    pub ip: Option<String>,
    /// Its user agent, likewise.
    pub user_agent: Option<String>,
    /// When the rating was last written, RFC 3339 UTC.
    pub rated_at: String,
    /// The interface the call was asked through.
    pub interface: Asked,
    /// Whether the call was asked private.
    pub private: bool,
    /// The question, on one line and cut to 200 characters.
    pub question: String,
    /// Why the retirement pass retired the call, when it has.
    pub retired: Option<String>,
}

/// A page of the queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueuePage {
    /// Newest first (by when each was opened).
    pub items: Vec<QueueItem>,
    /// Pass back as `cursor` for the next page; `None` on the last.
    pub next: Option<String>,
}

/// One item with everything stored about its call.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct QueueDetail {
    /// The item.
    pub item: QueueItem,
    /// The call: question, answer, citations, cards, runs and models,
    /// retired state, every rating.
    pub call: CallDetail,
}

/// Items per tag, by status. An item with two tags is in both rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueueCount {
    /// The tag; `None` for the items with none (a comment not tagged yet,
    /// or re-rated without one).
    pub tag: Option<FeedbackTag>,
    /// Open.
    pub open: i64,
    /// Resolved.
    pub resolved: i64,
    /// Dismissed.
    pub dismissed: i64,
}

/// One row of the queue query, before it is read into a [`QueueItem`].
struct Row {
    at_micros: i64,
    id: Uuid,
    call_id: Uuid,
    status: String,
    opened_at: String,
    resolved_at: Option<String>,
    note: Option<String>,
    fixed_by: Option<String>,
    score: i16,
    comment: Option<String>,
    commented_at: Option<String>,
    tags: Option<Vec<String>>,
    tagged_by: Option<String>,
    rater_kind: String,
    user_id: String,
    web_name: Option<String>,
    is_judge: bool,
    ip: Option<String>,
    user_agent: Option<String>,
    rated_at: String,
    interface: String,
    confidence: String,
    source: String,
    private: bool,
    question: String,
    retired_reason: Option<String>,
}

impl Row {
    /// The item, or `None` (and a WARN naming it and its call) when a value
    /// in it, or in its call, is one this build does not know (a tag, an
    /// interface): a newer build of the same major may write one. The call's confidence and
    /// source are checked too, though the item does not carry them, so an
    /// item is listed exactly when [`show`] can open it (`admin::call`
    /// reads both).
    fn readable(self) -> Option<QueueItem> {
        let (id, call) = (self.id, self.call_id);
        self.item()
            .inspect_err(|e| {
                if crate::unread::first(crate::unread::Site::Queue, id) {
                    tracing::warn!(item = %id, call = %call, error = %format_args!("{e:#}"), "a feedback item does not read; left out of the queue (logged once)");
                }
            })
            .ok()
    }

    fn item(self) -> Result<QueueItem, JudgeError> {
        crate::feed::stored::<judge_core::Confidence>(&self.confidence, "confidence")?;
        crate::feed::stored::<judge_core::Source>(&self.source, "source")?;
        Ok(QueueItem {
            id: self.id,
            call: self.call_id,
            status: stored(&self.status, "feedback_queue.status", QueueStatus::parse)?,
            opened_at: self.opened_at,
            resolved_at: self.resolved_at,
            note: self.note,
            fixed_by: self.fixed_by,
            score: score_id(self.score)?.to_owned(),
            comment: self.comment,
            commented_at: self.commented_at,
            tags: stored_tags(self.tags.as_deref())?,
            tagged_by: self
                .tagged_by
                .as_deref()
                .map(|t| stored(t, "ratings.tagged_by", TaggedBy::parse))
                .transpose()?,
            rater_kind: stored(&self.rater_kind, "ratings.rater_kind", RaterKind::parse)?,
            rater: self.user_id,
            rater_name: self.web_name,
            judge: self.is_judge,
            ip: self.ip,
            user_agent: self.user_agent,
            rated_at: self.rated_at,
            interface: stored(&self.interface, "calls.interface", Asked::parse)?,
            private: self.private,
            question: one_line(&self.question),
            retired: self.retired_reason,
        })
    }
}

fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(QUESTION_CHARS) {
        Some((cut, _)) => format!("{}…", flat.get(..cut).unwrap_or(&flat)),
        None => flat,
    }
}

/// The newest [`PAGE_SIZE`] items matching `filter` before `after` (from the
/// newest when `None`). An item holding a value this build does not read is
/// left out, with a WARN ([`Row::readable`]), so a page can hold fewer than
/// [`PAGE_SIZE`] and still have a next one.
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn list(
    pool: &PgPool,
    filter: QueueFilter,
    after: Option<Cursor>,
) -> Result<QueuePage, JudgeError> {
    let limit = i64::try_from(PAGE_SIZE)
        .unwrap_or(i64::MAX)
        .saturating_add(1);
    let rows = sqlx::query_as!(
        Row,
        r#"
        SELECT (extract(epoch FROM q.opened_at) * 1000000)::bigint AS "at_micros!",
               q.id, q.call_id, q.status,
               to_char(q.opened_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS "opened_at!",
               to_char(q.resolved_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS resolved_at,
               q.note, q.fixed_by, r.score, r.comment,
               to_char(r.commented_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS commented_at,
               r.tags, r.tagged_by,
               r.rater_kind, r.user_id, r.web_name, r.is_judge, host(r.ip) AS ip, r.user_agent,
               to_char(r.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS "rated_at!",
               c.interface, c.confidence, c.source, c.private, c.question, c.retired_reason
        FROM feedback_queue q
        JOIN ratings r ON r.call_id = q.call_id AND r.user_id = q.user_id
        JOIN calls c ON c.id = q.call_id
        WHERE ($1::text IS NULL OR q.status = $1)
          AND ($2::text IS NULL OR coalesce($2 = ANY(r.tags), false))
          -- Nothing tagged spam, harassment or junk unless asked for
          -- (`$8`), whatever else it is tagged. An untagged comment has no
          -- array to overlap, hence the coalesce.
          AND ($8::boolean OR NOT coalesce(r.tags && $9::text[], false))
          AND ($3::text IS NULL OR c.interface = $3)
          AND ($4::text IS NULL OR r.rater_kind = $4)
          AND ($5::bigint IS NULL
               OR (q.opened_at, q.id) < ('epoch'::timestamptz + $5 * interval '1 microsecond', $6))
        ORDER BY q.opened_at DESC, q.id DESC
        LIMIT $7
        "#,
        filter.status.map(QueueStatus::id),
        filter.tag.map(FeedbackTag::id),
        filter.asked.map(Asked::id),
        filter.rater.map(RaterKind::id),
        after.map(Cursor::at_micros),
        after.map_or(Uuid::nil(), Cursor::id),
        limit,
        filter.unwanted || filter.tag.is_some_and(FeedbackTag::unwanted),
        &unwanted_ids(),
    )
    .fetch_all(pool)
    .await
    .map_err(upstream("read the feedback queue"))?;
    let mut rows = rows;
    let next = if rows.len() > PAGE_SIZE {
        rows.truncate(PAGE_SIZE);
        rows.last()
            .map(|r| Cursor::new(r.at_micros, r.id).to_string())
    } else {
        None
    };
    // The cursor above is the last row read, so an item left out here still
    // moves the next page past it.
    let items = rows.into_iter().filter_map(Row::readable).collect();
    Ok(QueuePage { items, next })
}

/// Item `id`; `None` when there is none, and for one the queue leaves out
/// as unreadable ([`Row::readable`]).
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn item(pool: &PgPool, id: Uuid) -> Result<Option<QueueItem>, JudgeError> {
    Ok(sqlx::query_as!(
        Row,
        r#"
        SELECT (extract(epoch FROM q.opened_at) * 1000000)::bigint AS "at_micros!",
               q.id, q.call_id, q.status,
               to_char(q.opened_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS "opened_at!",
               to_char(q.resolved_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS resolved_at,
               q.note, q.fixed_by, r.score, r.comment,
               to_char(r.commented_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS commented_at,
               r.tags, r.tagged_by,
               r.rater_kind, r.user_id, r.web_name, r.is_judge, host(r.ip) AS ip, r.user_agent,
               to_char(r.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS "rated_at!",
               c.interface, c.confidence, c.source, c.private, c.question, c.retired_reason
        FROM feedback_queue q
        JOIN ratings r ON r.call_id = q.call_id AND r.user_id = q.user_id
        JOIN calls c ON c.id = q.call_id
        WHERE q.id = $1
        "#,
        id,
    )
    .fetch_optional(pool)
    .await
    .map_err(upstream("read a queue item"))?
    .and_then(Row::readable))
}

/// Item `id` with everything stored about its call, and the names the
/// call's citation labels need; `None` when there is no such item, or it
/// does not read ([`item`]).
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn show(pool: &PgPool, id: Uuid) -> Result<Option<(QueueDetail, Names)>, JudgeError> {
    let Some(item) = item(pool, id).await? else {
        return Ok(None);
    };
    let Some((call, names)) = crate::admin::call(pool, judge_core::CallId::new(item.call)).await?
    else {
        // The call went (the retention) between the two reads, and the item
        // with it. ([`item`] has already left out a call `admin::call`
        // would not read.)
        return Ok(None);
    };
    Ok(Some((QueueDetail { item, call }, names)))
}

/// Close item `id` as `close` says: resolved or dismissed, with its note
/// and what fixed it, now. Closing a closed item again replaces all three.
/// `None` when there is no such item, and for one the queue leaves out as
/// unreadable, which is left as it is.
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn close(
    pool: &PgPool,
    id: Uuid,
    close: &Close,
) -> Result<Option<QueueItem>, JudgeError> {
    // An item the queue does not show cannot be closed from it either.
    if item(pool, id).await?.is_none() {
        return Ok(None);
    }
    let closed = sqlx::query_scalar!(
        r#"
        UPDATE feedback_queue
        SET status = $2, note = $3, fixed_by = $4, resolved_at = now()
        WHERE id = $1
        RETURNING id
        "#,
        id,
        close.closing.status().id(),
        AsRef::<str>::as_ref(&close.note),
        close.fixed_by.as_ref().map(AsRef::<str>::as_ref),
    )
    .fetch_optional(pool)
    .await
    .map_err(upstream("close a queue item"))?;
    match closed {
        Some(id) => item(pool, id).await,
        None => Ok(None),
    }
}

/// What became of tagging an item ([`retag`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retag {
    /// Tagged: the item as it now stands.
    Tagged(Box<QueueItem>),
    /// There is no such item, or the queue leaves it out as unreadable.
    Missing,
    /// Its rating has no comment to tag: the rater re-rated without one,
    /// or (a rating from before 3.0) chose a category and wrote nothing.
    NoComment,
    /// The comment is not the one the operator read (`seen`): the rater
    /// has replaced it since. Nothing was tagged.
    Replaced,
}

/// File item `id`'s comment under `tags`, as the operator's: the model
/// never tags over them, and they stand until the rater replaces the
/// comment. With `seen` (the item's [`QueueItem::commented_at`] as the
/// operator read it) they are written only if the comment is still that
/// one, so tags chosen for one comment are never put on its replacement.
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn retag(
    pool: &PgPool,
    id: Uuid,
    tags: &Tags,
    seen: Option<&str>,
) -> Result<Retag, JudgeError> {
    // An item the queue does not show cannot be tagged from it either.
    let Some(now) = item(pool, id).await? else {
        return Ok(Retag::Missing);
    };
    if now.comment.is_none() {
        return Ok(Retag::NoComment);
    }
    let ids: Vec<String> = tags.ids().into_iter().map(str::to_owned).collect();
    // The comment's time is compared in the statement that writes, as the
    // text the item carries: a rater's replacement between the read above
    // and here is refused like one before it.
    let tagged = sqlx::query_scalar!(
        r#"
        UPDATE ratings r
        SET tags = $2, tagged_by = 'operator', tagged_at = now()
        FROM feedback_queue q
        WHERE q.id = $1 AND r.call_id = q.call_id AND r.user_id = q.user_id
          AND r.comment IS NOT NULL
          AND ($3::text IS NULL
               OR to_char(r.commented_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') = $3)
        RETURNING q.id
        "#,
        id,
        &ids,
        seen,
    )
    .fetch_optional(pool)
    .await
    .map_err(upstream("tag a queue item"))?;
    if tagged.is_none() {
        // Not written: the comment went or changed since the read above.
        return Ok(match item(pool, id).await? {
            None => Retag::Missing,
            Some(i) if i.comment.is_none() => Retag::NoComment,
            Some(_) => Retag::Replaced,
        });
    }
    Ok(item(pool, id)
        .await?
        .map_or(Retag::Missing, |i| Retag::Tagged(Box::new(i))))
}

/// How many items there are per tag and status, every tag listed (a zero
/// row included) in [`FeedbackTag::ALL`]'s order, then the items with no
/// tag when there are any. An item with two tags is counted under both, so
/// the rows add up to more than the items there are.
/// Items under a tag this build does not know are left out of the counts,
/// with a WARN; an item unreadable for another reason (its call's
/// interface, its rater's kind) is still counted, though [`list`] leaves it
/// out.
///
/// # Errors
/// `Upstream` from sqlx.
pub async fn counts(pool: &PgPool) -> Result<Vec<QueueCount>, JudgeError> {
    let rows = sqlx::query!(
        r#"
        SELECT t.tag,
               count(*) FILTER (WHERE q.status = 'open') AS "open!",
               count(*) FILTER (WHERE q.status = 'resolved') AS "resolved!",
               count(*) FILTER (WHERE q.status = 'dismissed') AS "dismissed!"
        FROM feedback_queue q
        JOIN ratings r ON r.call_id = q.call_id AND r.user_id = q.user_id
        LEFT JOIN LATERAL unnest(r.tags) AS t(tag) ON true
        GROUP BY t.tag
        "#
    )
    .fetch_all(pool)
    .await
    .map_err(upstream("count the feedback queue"))?;
    let mut read = rows
        .into_iter()
        .filter_map(|r| {
            let tag = match r.tag.as_deref() {
                None => None,
                Some(t) => match stored(t, "ratings.tags", FeedbackTag::parse) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        tracing::warn!(error = %format_args!("{e:#}"), "feedback items under an unknown tag; left out of the counts");
                        return None;
                    }
                },
            };
            Some(QueueCount {
                tag,
                open: r.open,
                resolved: r.resolved,
                dismissed: r.dismissed,
            })
        })
        .collect::<Vec<_>>();
    let mut out: Vec<QueueCount> = FeedbackTag::ALL
        .into_iter()
        .map(|t| {
            read.iter()
                .find(|r| r.tag == Some(t))
                .copied()
                .unwrap_or(QueueCount {
                    tag: Some(t),
                    open: 0,
                    resolved: 0,
                    dismissed: 0,
                })
        })
        .collect();
    read.retain(|r| r.tag.is_none());
    out.extend(read);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_defaults_to_90_and_refuses_out_of_range() {
        assert_eq!(IpDays::parse(None).map(IpDays::get), Ok(90));
        assert_eq!(IpDays::parse(Some("  ")).map(IpDays::get), Ok(90));
        assert_eq!(IpDays::parse(Some(" 30 ")).map(IpDays::get), Ok(30));
        assert_eq!(IpDays::parse(Some("3650")).map(IpDays::get), Ok(3650));
        for bad in ["0", "3651", "-1", "90d", "1.5"] {
            assert_eq!(IpDays::parse(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    use std::num::NonZeroU64;

    use judge_core::{
        CallId, CallStore, Closing, Commented, Earlier, FeedbackText, FixedBy, QueueNote, Rated,
        RatedNew, Rater, RaterId, Rating, Score, UserAgent, WebName,
    };

    use crate::db::PgCallStore;

    /// A stored call asked through `interface`, `secs_ago` seconds ago.
    async fn call(pool: &PgPool, interface: &str, secs_ago: u32) -> anyhow::Result<CallId> {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO calls (thread_id, interface, private, question, answer, category, source, \
             confidence, citations, context_ids, cr_version, created_at) \
             VALUES ('t', $1, false, 'does trample\nstack?', 'No.', 'combat', 'cr', 'high', \
                     '[{\"kind\":\"rule\",\"id\":\"702.19b\",\"quote\":\"Trample.\"}]', '{}', \
                     '20260819', now() - make_interval(secs => $2)) RETURNING id",
        )
        .bind(interface)
        .bind(f64::from(secs_ago))
        .fetch_one(pool)
        .await?;
        Ok(CallId::new(id))
    }

    fn discord(id: u64) -> Rater {
        Rater::Discord {
            user: NonZeroU64::new(id).unwrap_or(NonZeroU64::MIN),
            judge: false,
        }
    }

    fn web(n: u128) -> Rater {
        Rater::Web {
            session: Uuid::from_u128(n),
            name: WebName::try_new("Jaya").ok(),
            ip: "203.0.113.7".parse().ok(),
            user_agent: UserAgent::keep("Mozilla/5.0"),
        }
    }

    /// `score` with `comment` (none when blank).
    fn commented(score: Score, comment: &str) -> Rating {
        Rating::new(score, FeedbackText::optional(comment).ok().flatten())
    }

    fn tags(tags: &[FeedbackTag]) -> anyhow::Result<Tags> {
        Tags::new(tags.iter().copied()).ok_or_else(|| anyhow::anyhow!("no tags"))
    }

    fn resolve(note: &str) -> anyhow::Result<Close> {
        Ok(Close {
            closing: Closing::Resolved,
            note: QueueNote::try_new(note)?,
            fixed_by: FixedBy::optional("notes.yaml: Dark Confidant")?,
        })
    }

    async fn only_item(pool: &PgPool) -> anyhow::Result<QueueItem> {
        let page = list(pool, QueueFilter::default(), None).await?;
        anyhow::ensure!(page.items.len() == 1, "{} items", page.items.len());
        page.items
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("no item"))
    }

    /// A comment opens an item, on either verdict; the operator tags and
    /// closes it; a replaced comment reopens it with the operator's note
    /// kept, and the rating holds only the new comment, untagged again.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn a_comment_opens_an_item_and_a_replaced_one_reopens_it(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        let rated = store
            .rate(
                c,
                &discord(42),
                &commented(Score::Incorrect, " Bob, not Bob Jr. "),
            )
            .await?;
        assert_eq!(rated, Rated::Recorded);
        let item = only_item(&pool).await?;
        assert_eq!(item.status, QueueStatus::Open);
        assert_eq!(item.score, "incorrect");
        assert_eq!(item.comment.as_deref(), Some("Bob, not Bob Jr."));
        assert_eq!((item.tags.as_slice(), item.tagged_by), (&[][..], None));
        assert_eq!(
            (item.rater_kind, item.rater.as_str()),
            (RaterKind::Discord, "42")
        );
        assert_eq!(item.question, "does trample stack?");
        assert_eq!(item.interface, Asked::Discord);
        let rater = RaterId::Discord(NonZeroU64::new(42).unwrap_or(NonZeroU64::MIN));
        assert_eq!(
            store.earlier_rating(c, rater).await?,
            Some(Earlier {
                score: Score::Incorrect,
                comment: Some("Bob, not Bob Jr.".to_owned())
            })
        );

        let Retag::Tagged(tagged) =
            retag(&pool, item.id, &tags(&[FeedbackTag::WrongCard])?, None).await?
        else {
            anyhow::bail!("tagged nothing");
        };
        assert_eq!(
            (tagged.tags.as_slice(), tagged.tagged_by),
            (&[FeedbackTag::WrongCard][..], Some(TaggedBy::Operator))
        );
        let closed = close(&pool, item.id, &resolve("added a note")?)
            .await?
            .ok_or_else(|| anyhow::anyhow!("closed nothing"))?;
        assert_eq!(closed.status, QueueStatus::Resolved);
        assert!(closed.resolved_at.is_some());
        assert_eq!(
            closed.fixed_by.as_deref(),
            Some("notes.yaml: Dark Confidant")
        );

        // A Correct's comment is work for the queue like an Incorrect's.
        store
            .rate(c, &discord(42), &commented(Score::Correct, "also 702.19b"))
            .await?;
        let reopened = only_item(&pool).await?;
        assert_eq!(reopened.id, item.id, "the same item");
        assert_eq!(reopened.status, QueueStatus::Open);
        assert_eq!(reopened.resolved_at, None);
        assert_eq!(
            reopened.note.as_deref(),
            Some("added a note"),
            "the note is kept"
        );
        assert_eq!(reopened.score, "correct");
        assert_eq!(reopened.comment.as_deref(), Some("also 702.19b"));
        assert_eq!(
            (reopened.tags.as_slice(), reopened.tagged_by),
            (&[][..], None),
            "the tags were for the comment it replaced"
        );
        assert_eq!(close(&pool, Uuid::nil(), &resolve("x")?).await?, None);
        assert_eq!(
            retag(&pool, Uuid::nil(), &tags(&[FeedbackTag::Other])?, None).await?,
            Retag::Missing
        );
        Ok(())
    }

    /// An item holding a value this build does not read (an interface,
    /// rater kind or tag a newer build of the same major may write, or a
    /// call `admin::call` would not read) is left out of the list, is
    /// `None` by id, cannot be opened, tagged or closed, and does not fail
    /// the counts; every item the list shows opens.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn an_unreadable_item_is_left_out_everywhere_alike(pool: PgPool) -> anyhow::Result<()> {
        // What a newer build's migration could relax.
        for sql in [
            "ALTER TABLE calls DROP CONSTRAINT calls_interface_check",
            "ALTER TABLE ratings DROP CONSTRAINT ratings_tags_check",
            "ALTER TABLE ratings DROP CONSTRAINT ratings_rater_kind_check",
        ] {
            sqlx::query(sql).execute(&pool).await?;
        }
        let store = PgCallStore::new(pool.clone());
        let wrong = commented(Score::Incorrect, "wrong card");
        let mut calls = vec![];
        for n in 0..5_u32 {
            let c = call(&pool, "discord", n).await?;
            store.rate(c, &discord(42), &wrong).await?;
            calls.push(c.into_inner());
        }
        let [good, bad @ ..] = calls.as_slice() else {
            anyhow::bail!("five calls");
        };
        for (sql, c) in [
            "UPDATE calls SET interface = 'telegram' WHERE id = $1",
            "UPDATE calls SET confidence = 'certain' WHERE id = $1",
            "UPDATE ratings SET tags = '{a_newer_tag}', tagged_by = 'model', tagged_at = now() \
             WHERE call_id = $1",
            "UPDATE ratings SET rater_kind = 'matrix' WHERE call_id = $1",
        ]
        .into_iter()
        .zip(bad)
        {
            sqlx::query(sql).bind(c).execute(&pool).await?;
        }
        let item_of = |c: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM feedback_queue WHERE call_id = $1")
                    .bind(c)
                    .fetch_one(&pool)
                    .await
            }
        };

        let shown = only_item(&pool).await?;
        assert_eq!(shown.call, *good);
        assert!(
            show(&pool, shown.id).await?.is_some(),
            "a listed item opens"
        );
        for c in bad {
            let id = item_of(*c).await?;
            assert_eq!(item(&pool, id).await?, None, "{c}");
            assert!(show(&pool, id).await?.is_none(), "{c}");
            assert_eq!(close(&pool, id, &resolve("x")?).await?, None, "{c}");
            assert_eq!(
                retag(&pool, id, &tags(&[FeedbackTag::Other])?, None).await?,
                Retag::Missing,
                "{c}"
            );
        }
        let still_open: i64 =
            sqlx::query_scalar("SELECT count(*) FROM feedback_queue WHERE status = 'open'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(still_open, 5, "an unreadable item is not closed");
        let counted: i64 = counts(&pool).await?.iter().map(|c| c.open).sum();
        assert_eq!(counted, 4, "the unknown tag is left out of the counts");
        Ok(())
    }

    /// `/forget` locks a user's ratings before their items, the order a
    /// rating takes them in. With a rating held mid-write (its row written,
    /// its item next), `/forget` waits on the rating row and holds no item,
    /// so the writer's item write goes through and neither is aborted as a
    /// deadlock. (Items first deadlocked here.)
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn forget_waits_for_a_rating_in_flight_without_deadlock(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        store
            .rate(c, &discord(42), &commented(Score::Incorrect, "no"))
            .await?;
        let mut writer = pool.begin().await?;
        sqlx::query("UPDATE ratings SET score = 3 WHERE user_id = '42'")
            .execute(&mut *writer)
            .await?;
        let forget = tokio::spawn({
            let store = store.clone();
            async move { store.forget_user("42").await }
        });
        // Until `/forget` is blocked on a lock (the rating row).
        let mut blocked = false;
        for _ in 0..500 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&pool)
            .await?;
            if waiting > 0 {
                blocked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        anyhow::ensure!(blocked, "/forget never waited on the rating in flight");
        sqlx::query("UPDATE feedback_queue SET opened_at = now() WHERE user_id = '42'")
            .execute(&mut *writer)
            .await?;
        writer.commit().await?;
        let gone = forget.await??;
        assert_eq!((gone.ratings, gone.feedback), (1, 1));
        Ok(())
    }

    /// A first-only rating never replaces: the rater's earlier one stays
    /// and comes back, saying whether it has a comment.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn a_first_rating_only_never_replaces(pool: PgPool) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "web", 0).await?;
        let wrong = commented(Score::Incorrect, "wrong card");
        assert_eq!(
            store.rate_if_new(c, &web(1), &wrong).await?,
            RatedNew::Recorded
        );
        let correct = Rating::bare(Score::Correct);
        assert_eq!(
            store.rate_if_new(c, &web(1), &correct).await?,
            RatedNew::Taken(Earlier {
                score: Score::Incorrect,
                comment: Some("wrong card".to_owned())
            })
        );
        let left: (i16, Option<String>) =
            sqlx::query_as("SELECT score, comment FROM ratings WHERE call_id = $1")
                .bind(c.into_inner())
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            left,
            (1, Some("wrong card".to_owned())),
            "the earlier rating stays"
        );
        assert_eq!(
            store
                .rate_if_new(CallId::new(Uuid::nil()), &web(1), &correct)
                .await?,
            RatedNew::CallGone
        );
        Ok(())
    }

    /// Re-rating without a comment leaves an item the operator wrote on,
    /// and drops one nobody did. What is left has nothing to tag.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn re_rating_without_a_comment_keeps_a_noted_item_and_drops_a_bare_one(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        let outdated = commented(Score::Incorrect, "the CR changed this");
        store.rate(c, &discord(1), &outdated).await?;
        store.rate(c, &discord(2), &outdated).await?;
        let noted = list(&pool, QueueFilter::default(), None)
            .await?
            .items
            .into_iter()
            .find(|i| i.rater == "1")
            .ok_or_else(|| anyhow::anyhow!("rater 1's item"))?;
        retag(&pool, noted.id, &tags(&[FeedbackTag::Outdated])?, None).await?;
        close(&pool, noted.id, &resolve("was right after all")?).await?;
        store
            .rate(c, &discord(1), &Rating::bare(Score::Correct))
            .await?;
        store
            .rate(c, &discord(2), &Rating::bare(Score::Incorrect))
            .await?;
        let left = only_item(&pool).await?;
        assert_eq!(left.id, noted.id);
        assert_eq!(left.score, "correct");
        assert_eq!(left.comment, None);
        assert!(left.tags.is_empty(), "the tags went with the comment");
        assert_eq!(left.status, QueueStatus::Resolved);
        let comments: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ratings WHERE comment IS NOT NULL OR tags IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(comments, 0, "a bare rating keeps no comment and no tags");
        assert_eq!(
            retag(&pool, left.id, &tags(&[FeedbackTag::Other])?, None).await?,
            Retag::NoComment,
            "there is no comment left to tag"
        );
        Ok(())
    }

    /// The prior-call view counts Discord ratings only: a web rating never
    /// moves a call's standing.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn calls_rated_ignores_web_ratings(pool: PgPool) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "web", 0).await?;
        let standing = |pool: PgPool| async move {
            sqlx::query_as::<_, (i32, f32)>(
                "SELECT n, effective_score FROM calls_rated WHERE call_id = $1",
            )
            .bind(c.into_inner())
            .fetch_one(&pool)
            .await
        };
        let before = standing(pool.clone()).await?;
        for n in 1..=4 {
            store
                .rate(c, &web(n), &commented(Score::Incorrect, "no"))
                .await?;
        }
        assert_eq!(
            standing(pool.clone()).await?,
            before,
            "web ratings moved it"
        );
        store
            .rate(c, &discord(9), &Rating::bare(Score::Correct))
            .await?;
        let (n, _) = standing(pool.clone()).await?;
        assert_eq!(n, 1);
        // The web items are in the queue all the same.
        let web_items = list(
            &pool,
            QueueFilter {
                rater: Some(RaterKind::Web),
                ..QueueFilter::default()
            },
            None,
        )
        .await?;
        assert_eq!(web_items.items.len(), 4);
        let first = web_items
            .items
            .first()
            .ok_or_else(|| anyhow::anyhow!("item"))?;
        assert!(first.rater.starts_with("web:"), "{}", first.rater);
        assert_eq!(first.rater_name.as_deref(), Some("Jaya"));
        assert_eq!(first.ip.as_deref(), Some("203.0.113.7"));
        Ok(())
    }

    /// A web rating as the sweep leaves it: rater, address, user agent,
    /// comment.
    type Kept = (String, Option<String>, Option<String>, Option<String>);

    /// The sweep clears an old web rating's address and user agent and
    /// keeps its comment; every rating written runs it.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn the_sweep_clears_old_addresses_and_keeps_the_feedback(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let days = IpDays::new(90).ok_or_else(|| anyhow::anyhow!("90"))?;
        let store = PgCallStore::new(pool.clone()).with_ip_days(days);
        let c = call(&pool, "web", 0).await?;
        let wrong = commented(Score::Incorrect, "no");
        store.rate(c, &web(1), &wrong).await?;
        store.rate(c, &web(2), &wrong).await?;
        sqlx::query("UPDATE ratings SET ts = now() - interval '91 days' WHERE user_id = $1")
            .bind(RaterId::Web(Uuid::from_u128(1)).stored())
            .execute(&pool)
            .await?;
        // A Discord rating on another call is a feedback write too.
        let other = call(&pool, "discord", 0).await?;
        store
            .rate(other, &discord(5), &Rating::bare(Score::Correct))
            .await?;
        let rows: Vec<Kept> = sqlx::query_as(
            "SELECT user_id, host(ip), user_agent, comment FROM ratings \
             WHERE rater_kind = 'web' ORDER BY ts",
        )
        .fetch_all(&pool)
        .await?;
        let comment = Some("no".to_owned());
        assert_eq!(
            rows,
            vec![
                (
                    RaterId::Web(Uuid::from_u128(1)).stored(),
                    None,
                    None,
                    comment.clone()
                ),
                (
                    RaterId::Web(Uuid::from_u128(2)).stored(),
                    Some("203.0.113.7".to_owned()),
                    Some("Mozilla/5.0".to_owned()),
                    comment
                ),
            ]
        );
        // The refresh's step clears what is old by then, nothing more.
        sqlx::query("UPDATE ratings SET ts = now() - interval '31 days'")
            .execute(&pool)
            .await?;
        let short = IpDays::new(30).ok_or_else(|| anyhow::anyhow!("30"))?;
        assert_eq!(sweep(&pool, short).await?, 1);
        assert_eq!(sweep(&pool, short).await?, 0);
        Ok(())
    }

    /// A rating without a comment has no item; the schema refuses a score
    /// that is neither verdict, an empty comment, a comment without its
    /// time, tags that are empty, unknown or without their tagger, and a
    /// web field on a Discord rating.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn a_bare_rating_has_no_item_and_the_schema_holds_the_shape(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        store
            .rate(c, &discord(7), &Rating::bare(Score::Incorrect))
            .await?;
        assert!(
            list(&pool, QueueFilter::default(), None)
                .await?
                .items
                .is_empty()
        );
        let seven = RaterId::Discord(NonZeroU64::new(7).unwrap_or(NonZeroU64::MIN));
        assert_eq!(
            store.earlier_rating(c, seven).await?,
            Some(Earlier {
                score: Score::Incorrect,
                comment: None
            })
        );
        let ok = "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tags, \
                  tagged_by, tagged_at) VALUES ($1, '9', 3, 'also 702.19b', now(), \
                  '{additional_context,other}', 'model', now())";
        sqlx::query(ok).bind(c.into_inner()).execute(&pool).await?;
        for bad in [
            // Partially correct is gone, and 0 and 4 never were.
            "INSERT INTO ratings (call_id, user_id, score) VALUES ($1, '8', 2)",
            "INSERT INTO ratings (call_id, user_id, score) VALUES ($1, '8', 0)",
            "INSERT INTO ratings (call_id, user_id, score) VALUES ($1, '8', 4)",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at) \
             VALUES ($1, '8', 1, '', now())",
            // A comment and its time go together.
            "INSERT INTO ratings (call_id, user_id, score, comment) VALUES ($1, '8', 1, 'x')",
            "INSERT INTO ratings (call_id, user_id, score, commented_at) VALUES ($1, '8', 1, now())",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tags, tagged_by, \
             tagged_at) VALUES ($1, '8', 1, 'x', now(), '{}', 'model', now())",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tags, tagged_by, \
             tagged_at) VALUES ($1, '8', 1, 'x', now(), '{wrong_conclusion}', 'model', now())",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tags, tagged_by, \
             tagged_at) VALUES ($1, '8', 1, 'x', now(), '{spam}', 'robot', now())",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tags) \
             VALUES ($1, '8', 1, 'x', now(), '{spam}')",
            "INSERT INTO ratings (call_id, user_id, score, comment, commented_at, tagged_by, \
             tagged_at) VALUES ($1, '8', 1, 'x', now(), 'model', now())",
            "INSERT INTO ratings (call_id, user_id, score, ip) VALUES ($1, '8', 1, '10.0.0.1')",
            "INSERT INTO ratings (call_id, user_id, score) VALUES ($1, 'web:x', 1)",
            "INSERT INTO ratings (call_id, user_id, score, rater_kind, is_judge) \
             VALUES ($1, 'web:x', 1, 'web', true)",
        ] {
            let refused = sqlx::query(bad).bind(c.into_inner()).execute(&pool).await;
            assert!(refused.is_err(), "{bad}");
        }
        Ok(())
    }

    /// The queue lists newest first, every filter narrows, what is tagged
    /// spam, harassment or junk is listed only when asked for, a page ends
    /// with a cursor, an item shows with its call's material, and the
    /// counts cover every tag.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn the_queue_filters_pages_shows_and_counts(pool: PgPool) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let on_discord = call(&pool, "discord", 60).await?;
        let on_web = call(&pool, "web", 30).await?;
        let spammed = call(&pool, "web", 90).await?;
        store
            .rate(
                on_discord,
                &discord(1),
                &commented(Score::Incorrect, "that is Bob Jr."),
            )
            .await?;
        store
            .rate(
                on_web,
                &web(1),
                &commented(Score::Correct, "702.19c is the better cite"),
            )
            .await?;
        store
            .rate(
                spammed,
                &web(2),
                &commented(Score::Incorrect, "buy cheap cards at example.com"),
            )
            .await?;
        let item_on = |c: CallId| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM feedback_queue WHERE call_id = $1")
                    .bind(c.into_inner())
                    .fetch_one(&pool)
                    .await
            }
        };
        retag(
            &pool,
            item_on(on_discord).await?,
            &tags(&[FeedbackTag::WrongCard])?,
            None,
        )
        .await?;
        retag(
            &pool,
            item_on(on_web).await?,
            &tags(&[FeedbackTag::BadCitation, FeedbackTag::AdditionalContext])?,
            None,
        )
        .await?;
        retag(
            &pool,
            item_on(spammed).await?,
            &tags(&[FeedbackTag::Spam])?,
            None,
        )
        .await?;

        let all = list(&pool, QueueFilter::default(), None).await?;
        let calls: Vec<Uuid> = all.items.iter().map(|i| i.call).collect();
        assert_eq!(
            calls,
            [on_web.into_inner(), on_discord.into_inner()],
            "newest first, and the spam is left out"
        );
        assert_eq!(all.next, None);
        let only = |f: QueueFilter| {
            let pool = pool.clone();
            async move {
                Ok::<_, anyhow::Error>(
                    list(&pool, f, None)
                        .await?
                        .items
                        .iter()
                        .map(|i| i.call)
                        .collect::<Vec<_>>(),
                )
            }
        };
        for f in [
            QueueFilter {
                tag: Some(FeedbackTag::WrongCard),
                ..QueueFilter::default()
            },
            QueueFilter {
                asked: Some(Asked::Discord),
                ..QueueFilter::default()
            },
            QueueFilter {
                rater: Some(RaterKind::Discord),
                ..QueueFilter::default()
            },
        ] {
            assert_eq!(only(f).await?, [on_discord.into_inner()], "{f:?}");
        }
        // Under a wanted tag, an item that is also unwanted stays out unless
        // asked for.
        retag(
            &pool,
            item_on(spammed).await?,
            &tags(&[FeedbackTag::Spam, FeedbackTag::WrongCard])?,
            None,
        )
        .await?;
        let wrong_card = QueueFilter {
            tag: Some(FeedbackTag::WrongCard),
            ..QueueFilter::default()
        };
        assert_eq!(only(wrong_card).await?, [on_discord.into_inner()]);
        assert_eq!(
            only(QueueFilter {
                unwanted: true,
                ..wrong_card
            })
            .await?,
            [spammed.into_inner(), on_discord.into_inner()]
        );
        retag(
            &pool,
            item_on(spammed).await?,
            &tags(&[FeedbackTag::Spam])?,
            None,
        )
        .await?;
        // A comment is found under each of its tags.
        for tag in [FeedbackTag::BadCitation, FeedbackTag::AdditionalContext] {
            let f = QueueFilter {
                tag: Some(tag),
                ..QueueFilter::default()
            };
            assert_eq!(only(f).await?, [on_web.into_inner()], "{tag}");
        }
        // The unwanted: by name, or with everything else when asked for.
        for unwanted in [false, true] {
            let f = QueueFilter {
                tag: Some(FeedbackTag::Spam),
                unwanted,
                ..QueueFilter::default()
            };
            assert_eq!(only(f).await?, [spammed.into_inner()], "{f:?}");
        }
        assert_eq!(
            only(QueueFilter {
                unwanted: true,
                ..QueueFilter::default()
            })
            .await?,
            [
                spammed.into_inner(),
                on_web.into_inner(),
                on_discord.into_inner()
            ],
            "newest first: the spam was rated last"
        );
        assert!(
            only(QueueFilter {
                tag: Some(FeedbackTag::Junk),
                unwanted: true,
                ..QueueFilter::default()
            })
            .await?
            .is_empty()
        );
        assert!(
            only(QueueFilter {
                status: Some(QueueStatus::Dismissed),
                ..QueueFilter::default()
            })
            .await?
            .is_empty()
        );
        let first = all.items.first().ok_or_else(|| anyhow::anyhow!("item"))?;
        let dismissed = close(
            &pool,
            first.id,
            &Close {
                closing: Closing::Dismissed,
                note: QueueNote::try_new("not a problem")?,
                fixed_by: None,
            },
        )
        .await?;
        assert_eq!(dismissed.map(|i| i.status), Some(QueueStatus::Dismissed));

        let (detail, _) = show(&pool, first.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no detail"))?;
        assert_eq!(detail.call.answer, "No.");
        assert_eq!(detail.call.citations.len(), 1);
        let rating = detail
            .call
            .ratings
            .first()
            .ok_or_else(|| anyhow::anyhow!("rating"))?;
        assert_eq!(rating.kind, RaterKind::Web);
        assert_eq!(rating.score, "correct");
        assert_eq!(
            rating.comment.as_deref(),
            Some("702.19c is the better cite")
        );
        assert_eq!(
            (rating.tags.as_slice(), rating.tagged_by),
            (
                &[FeedbackTag::AdditionalContext, FeedbackTag::BadCitation][..],
                Some(TaggedBy::Operator)
            ),
            "in the list's order, whatever order they were given in"
        );
        assert!(show(&pool, Uuid::nil()).await?.is_none());

        let counted = counts(&pool).await?;
        assert_eq!(counted.len(), FeedbackTag::ALL.len(), "no untagged row");
        let of = |t| counted.iter().find(|n| n.tag == Some(t)).copied();
        assert_eq!(of(FeedbackTag::WrongCard).map(|n| n.open), Some(1));
        assert_eq!(of(FeedbackTag::Spam).map(|n| n.open), Some(1));
        // One item under two tags is in both rows.
        for tag in [FeedbackTag::BadCitation, FeedbackTag::AdditionalContext] {
            assert_eq!(
                of(tag).map(|n| (n.open, n.dismissed)),
                Some((0, 1)),
                "{tag}"
            );
        }
        assert_eq!(of(FeedbackTag::Junk).map(|n| n.open), Some(0));

        // Past a page: the cursor picks up where it ended. These are not
        // tagged yet, and are counted as such.
        for n in 0..u64::try_from(PAGE_SIZE)? {
            store
                .rate(
                    on_discord,
                    &discord(100 + n),
                    &commented(Score::Incorrect, "no"),
                )
                .await?;
        }
        let page = list(&pool, QueueFilter::default(), None).await?;
        assert_eq!(page.items.len(), PAGE_SIZE);
        let cursor: Cursor = page
            .next
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no cursor"))?
            .parse()
            .map_err(|()| anyhow::anyhow!("cursor"))?;
        let rest = list(&pool, QueueFilter::default(), Some(cursor)).await?;
        assert_eq!(rest.items.len(), 2);
        assert_eq!(rest.next, None);
        let counted = counts(&pool).await?;
        let untagged = counted
            .iter()
            .find(|n| n.tag.is_none())
            .ok_or_else(|| anyhow::anyhow!("no untagged row"))?;
        assert_eq!(i64::try_from(PAGE_SIZE)?, untagged.open);
        Ok(())
    }

    /// A comment written onto a rating that is still what it was for
    /// changes the comment and nothing else: not the verdict, not when it
    /// was given, not whether it is a judge's. That is what keeps a comment
    /// added later from moving a call in or out of the examples.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn a_comment_is_written_onto_the_rating_as_it_stands(pool: PgPool) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        let judge = Rater::Discord {
            user: NonZeroU64::new(7).unwrap_or(NonZeroU64::MIN),
            judge: true,
        };
        store.rate(c, &judge, &Rating::bare(Score::Correct)).await?;
        // A later judge says otherwise: theirs is the newest judge rating.
        let second = Rater::Discord {
            user: NonZeroU64::new(8).unwrap_or(NonZeroU64::MIN),
            judge: true,
        };
        sqlx::query("UPDATE ratings SET ts = now() - interval '1 hour' WHERE user_id = '7'")
            .execute(&pool)
            .await?;
        store
            .rate(c, &second, &Rating::bare(Score::Incorrect))
            .await?;
        let standing = || {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, f32>(
                    "SELECT effective_score FROM calls_rated WHERE call_id = $1",
                )
                .bind(c.into_inner())
                .fetch_one(&pool)
                .await
            }
        };
        let row = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i16, bool, String, Option<String>)>(
                    "SELECT score, is_judge, ts::text, comment FROM ratings WHERE user_id = '7'",
                )
                .fetch_one(&pool)
                .await
            }
        };
        assert!((standing().await? - 1.0).abs() < f32::EPSILON);
        let (_, _, rated_at, _) = row().await?;

        // The first judge, who no longer holds the role, adds a comment.
        let no_longer = discord(7);
        let also = FeedbackText::try_new("also 702.19b")?;
        assert_eq!(
            store
                .comment(c, &no_longer, Score::Correct, Some(&also))
                .await?,
            Commented::Set
        );
        assert_eq!(
            row().await?,
            (3, true, rated_at.clone(), Some("also 702.19b".to_owned())),
            "the rating is as it was, with the comment"
        );
        assert!(
            (standing().await? - 1.0).abs() < f32::EPSILON,
            "the later judge's Incorrect still stands"
        );
        let item = only_item(&pool).await?;
        assert_eq!((item.score.as_str(), item.rater.as_str()), ("correct", "7"));

        // The same words again keep the operator's tags; other words drop them.
        let Retag::Tagged(_) = retag(
            &pool,
            item.id,
            &tags(&[FeedbackTag::AdditionalContext])?,
            None,
        )
        .await?
        else {
            anyhow::bail!("tagged nothing");
        };
        assert_eq!(
            store
                .comment(c, &no_longer, Score::Correct, Some(&also))
                .await?,
            Commented::Set
        );
        assert_eq!(
            only_item(&pool).await?.tags,
            [FeedbackTag::AdditionalContext]
        );
        let other = FeedbackText::try_new("and 702.19c")?;
        assert_eq!(
            store
                .comment(c, &no_longer, Score::Correct, Some(&other))
                .await?,
            Commented::Set
        );
        assert!(only_item(&pool).await?.tags.is_empty());

        // A comment for a Correct is refused once the rating is Incorrect
        // (a form left open, a button on an old confirmation), and the
        // rating on record comes back.
        store
            .rate(
                c,
                &no_longer,
                &commented(Score::Incorrect, "changed my mind"),
            )
            .await?;
        let incorrect = Earlier {
            score: Score::Incorrect,
            comment: Some("changed my mind".to_owned()),
        };
        assert_eq!(
            store
                .comment(c, &no_longer, Score::Correct, Some(&also))
                .await?,
            Commented::Refused(Some(incorrect.clone()))
        );
        assert_eq!(
            store.comment(c, &no_longer, Score::Correct, None).await?,
            Commented::Refused(Some(incorrect))
        );
        assert_eq!(
            store
                .comment(c, &discord(99), Score::Correct, Some(&also))
                .await?,
            Commented::Refused(None),
            "no rating to comment on"
        );
        // Taken off again: the item nobody wrote on goes with it.
        assert_eq!(
            store.comment(c, &no_longer, Score::Incorrect, None).await?,
            Commented::Removed
        );
        assert_eq!(
            store.comment(c, &no_longer, Score::Incorrect, None).await?,
            Commented::Unchanged
        );
        assert!(
            list(&pool, QueueFilter::default(), None)
                .await?
                .items
                .is_empty()
        );

        // A web rater's name is stored with the comment they add.
        let w = call(&pool, "web", 0).await?;
        let anonymous = Rater::Web {
            session: Uuid::from_u128(5),
            name: None,
            ip: "203.0.113.7".parse().ok(),
            user_agent: None,
        };
        store
            .rate(w, &anonymous, &Rating::bare(Score::Correct))
            .await?;
        assert_eq!(
            store
                .comment(w, &web(5), Score::Correct, Some(&also))
                .await?,
            Commented::Set
        );
        assert_eq!(only_item(&pool).await?.rater_name.as_deref(), Some("Jaya"));
        Ok(())
    }

    /// The same words sent again are the same comment: they keep their
    /// tags and its time, and do not reopen an item the operator dismissed.
    /// Other words are a new comment.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn the_same_words_again_keep_their_tags_and_reopen_nothing(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        let spam = commented(Score::Incorrect, "cheap cards at example.com");
        store.rate(c, &discord(1), &spam).await?;
        let item = only_item(&pool).await?;
        retag(&pool, item.id, &tags(&[FeedbackTag::Spam])?, None).await?;
        let dismiss = Close {
            closing: Closing::Dismissed,
            note: QueueNote::try_new("spam")?,
            fixed_by: None,
        };
        close(&pool, item.id, &dismiss).await?;
        let shown = QueueFilter {
            unwanted: true,
            ..QueueFilter::default()
        };

        // Rated again with the same words, as Correct this time.
        store
            .rate(
                c,
                &discord(1),
                &commented(Score::Correct, "cheap cards at example.com"),
            )
            .await?;
        let again = list(&pool, shown, None).await?.items;
        let [again] = again.as_slice() else {
            anyhow::bail!("{} items", again.len());
        };
        assert_eq!(again.score, "correct");
        assert_eq!(again.status, QueueStatus::Dismissed, "not reopened");
        assert_eq!(
            (again.tags.as_slice(), again.tagged_by),
            (&[FeedbackTag::Spam][..], Some(TaggedBy::Operator))
        );
        assert_eq!(again.commented_at, item.commented_at, "the same comment");

        // Other words: a new comment, untagged, and work for the queue.
        store
            .rate(
                c,
                &discord(1),
                &commented(Score::Correct, "sorry, 702.19b applies"),
            )
            .await?;
        let new = only_item(&pool).await?;
        assert_eq!(new.status, QueueStatus::Open);
        assert!(new.tags.is_empty());
        assert_ne!(new.commented_at, item.commented_at);
        Ok(())
    }

    /// Tags go on the comment the operator read. With the comment's time
    /// as they saw it, a tagging that arrives after the rater replaced the
    /// comment tags nothing.
    #[sqlx::test(migrator = "crate::MIGRATOR")]
    async fn tags_are_not_put_on_a_comment_the_operator_did_not_read(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let store = PgCallStore::new(pool.clone());
        let c = call(&pool, "discord", 0).await?;
        store
            .rate(
                c,
                &discord(1),
                &commented(Score::Incorrect, "buy cards at example.com"),
            )
            .await?;
        let read = only_item(&pool).await?;
        let seen = read
            .commented_at
            .clone()
            .ok_or_else(|| anyhow::anyhow!("a comment has its time"))?;
        assert!(seen.ends_with('Z') && seen.contains('.'), "{seen}");
        // The rater thinks better of it before the operator's click lands.
        store
            .rate(
                c,
                &discord(1),
                &commented(Score::Incorrect, "702.19b says otherwise"),
            )
            .await?;
        let spam = tags(&[FeedbackTag::Spam])?;
        assert_eq!(
            retag(&pool, read.id, &spam, Some(&seen)).await?,
            Retag::Replaced
        );
        let now = only_item(&pool).await?;
        assert!(now.tags.is_empty(), "the new comment is not tagged spam");
        // Read again, the tagging lands on what was read.
        let correction = tags(&[FeedbackTag::Correction])?;
        let Retag::Tagged(tagged) =
            retag(&pool, now.id, &correction, now.commented_at.as_deref()).await?
        else {
            anyhow::bail!("tagged nothing");
        };
        assert_eq!(tagged.tags, [FeedbackTag::Correction]);
        assert_eq!(
            retag(&pool, now.id, &spam, Some("not a time")).await?,
            Retag::Replaced
        );
        Ok(())
    }

    /// The 3.0 migration over ratings as 2.x stored them: a Partially
    /// correct becomes Incorrect (a judge's too, so the call leaves the
    /// examples), the two texts become the comment, the rater's category
    /// becomes their tag, and the old columns are gone.
    #[sqlx::test(migrations = false)]
    async fn the_migration_carries_ratings_from_before_it(pool: PgPool) -> anyhow::Result<()> {
        const THIS: i64 = 20_261_212_000_001;
        /// A rating after the migration: rater, score, comment, tags, who
        /// tagged it, and whether its times are the rating's own.
        type Row = (
            String,
            i16,
            Option<String>,
            Option<Vec<String>>,
            Option<String>,
            bool,
        );
        let mut tx = pool.begin().await?;
        for m in crate::MIGRATOR.iter().filter(|m| m.version < THIS) {
            sqlx::raw_sql(m.sql.clone()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let c = call(&pool, "discord", 0).await?;
        let long = ("w".repeat(1000), "r".repeat(1000));
        for (user, score, judge, kind, category, wrong, right) in [
            (
                "1",
                2_i16,
                false,
                "discord",
                Some("missed_part"),
                Some("w"),
                Some("r"),
            ),
            (
                "2",
                1,
                false,
                "discord",
                Some("wrong_conclusion"),
                None,
                None,
            ),
            ("3", 3, false, "discord", None, None, None),
            // From before ratings had reasons: a judge's Partially correct.
            ("4", 2, true, "discord", None, None, None),
            (
                "web:x",
                1,
                false,
                "web",
                Some("other"),
                None,
                Some("only right"),
            ),
            (
                "5",
                1,
                false,
                "discord",
                Some("outdated"),
                Some(long.0.as_str()),
                Some(long.1.as_str()),
            ),
        ] {
            sqlx::query(
                "INSERT INTO ratings (call_id, user_id, score, is_judge, rater_kind, category, \
                 what_wrong, right_answer, ts) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now() - interval '3 days')",
            )
            .bind(c.into_inner())
            .bind(user)
            .bind(score)
            .bind(judge)
            .bind(kind)
            .bind(category)
            .bind(wrong)
            .bind(right)
            .execute(&pool)
            .await?;
            if category.is_some() {
                sqlx::query("INSERT INTO feedback_queue (call_id, user_id) VALUES ($1, $2)")
                    .bind(c.into_inner())
                    .bind(user)
                    .execute(&pool)
                    .await?;
            }
        }
        let standing = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Option<i16>, f32)>(
                    "SELECT judge_score, effective_score FROM calls_rated WHERE call_id = $1",
                )
                .bind(c.into_inner())
                .fetch_one(&pool)
                .await
            }
        };
        assert_eq!(
            standing().await?,
            (Some(2), 2.0),
            "a judge's partial kept it"
        );

        let this = crate::MIGRATOR
            .iter()
            .find(|m| m.version == THIS)
            .ok_or_else(|| anyhow::anyhow!("no migration {THIS}"))?;
        sqlx::raw_sql(this.sql.clone()).execute(&pool).await?;

        let rows: Vec<Row> = sqlx::query_as(
            "SELECT user_id, score, comment, tags, tagged_by, \
                    tagged_at IS NOT DISTINCT FROM ts \
                    AND (commented_at IS NOT DISTINCT FROM ts OR comment IS NULL) \
                    AND (comment IS NULL) = (commented_at IS NULL) \
             FROM ratings ORDER BY user_id",
        )
        .fetch_all(&pool)
        .await?;
        let tagged = |tag: &str| (Some(vec![tag.to_owned()]), Some("rater".to_owned()));
        let row = |user: &str, score, comment: Option<&str>, tag: Option<&str>| {
            let (tags, by) = tag.map_or((None, None), tagged);
            (
                user.to_owned(),
                score,
                comment.map(str::to_owned),
                tags,
                by,
                // Tagged, and commented, when it was rated; untagged, the
                // tag's time is NULL like the rating's is not.
                tag.is_some(),
            )
        };
        // Two texts at their limit come through whole: two characters past
        // what a rater may write now, which the column allows for them.
        let joined = format!("{}\n\n{}", long.0, long.1);
        assert_eq!(joined.chars().count(), 2002);
        assert_eq!(
            rows,
            vec![
                row("1", 1, Some("w\n\nr"), Some("additional_context")),
                row("2", 1, None, Some("correction")),
                row("3", 3, None, None),
                row("4", 1, None, None),
                row("5", 1, Some(&joined), Some("outdated")),
                row("web:x", 1, Some("only right"), Some("other")),
            ]
        );
        assert_eq!(
            standing().await?,
            (Some(1), 1.0),
            "a judge's partial is an Incorrect now: the call leaves the examples"
        );
        let old: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE table_name = 'ratings' \
             AND column_name IN ('category', 'what_wrong', 'right_answer')",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(old, 0);
        // The items came through, and read: with the rater's tag, and the
        // one whose rater wrote nothing with no comment.
        let items = list(&pool, QueueFilter::default(), None).await?.items;
        assert_eq!(items.len(), 4);
        assert!(
            items
                .iter()
                .all(|i| i.tagged_by == Some(TaggedBy::Rater) && i.tags.len() == 1)
        );
        let bare = items
            .iter()
            .find(|i| i.rater == "2")
            .ok_or_else(|| anyhow::anyhow!("rater 2's item"))?;
        assert_eq!(
            (bare.comment.as_deref(), bare.tags.as_slice()),
            (None, &[FeedbackTag::Correction][..])
        );
        Ok(())
    }

    #[test]
    fn a_question_is_one_line_and_cut() {
        assert_eq!(one_line("a\n  b"), "a b");
        let long = "x".repeat(QUESTION_CHARS + 5);
        assert_eq!(one_line(&long).chars().count(), QUESTION_CHARS + 1);
    }
}
