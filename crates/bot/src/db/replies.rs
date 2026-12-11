//! What a Discord reply needs from the database beyond the call store:
//! which call one of the bot's messages shows (`discord_messages`), and the
//! single claim on a reply message (`reply_claims`). Neither holds text or
//! a user.

use judge_core::{CallId, JudgeError};
use sqlx::PgPool;

use super::upstream;

/// A Discord message id as the columns hold it.
fn stored(message_id: u64) -> Result<i64, JudgeError> {
    i64::try_from(message_id)
        .map_err(|_| JudgeError::Upstream(anyhow::anyhow!("message id {message_id} is past i64")))
}

/// Record that the bot's message `message_id` shows `call`, so a reply to
/// that message is a reply to that call. Recording it twice is harmless: a
/// message shows the call it was first recorded with.
///
/// # Errors
/// `Upstream` from sqlx (the call deleted since included), or a message id
/// past `i64` (Discord's never are).
pub async fn record_message(
    pool: &PgPool,
    message_id: u64,
    call: CallId,
) -> Result<(), JudgeError> {
    sqlx::query!(
        "INSERT INTO discord_messages (message_id, call_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        stored(message_id)?,
        call.into_inner(),
    )
    .execute(pool)
    .await
    .map_err(upstream("record a Discord message's call"))?;
    Ok(())
}

/// The call the bot's message `message_id` shows, if one was recorded.
///
/// # Errors
/// As [`record_message`].
pub async fn call_shown(pool: &PgPool, message_id: u64) -> Result<Option<CallId>, JudgeError> {
    let call = sqlx::query_scalar!(
        "SELECT call_id FROM discord_messages WHERE message_id = $1",
        stored(message_id)?,
    )
    .fetch_optional(pool)
    .await
    .map_err(upstream("read a Discord message's call"))?;
    Ok(call.map(CallId::new))
}

/// Take the reply message `message_id` to answer. `true` for the first
/// claim, `false` for every later one: another connection of this bot (the
/// other side of a deploy) already has it. The same statement deletes claims
/// older than a day.
///
/// # Errors
/// As [`record_message`].
pub async fn claim_reply(pool: &PgPool, message_id: u64) -> Result<bool, JudgeError> {
    let claimed = sqlx::query_scalar!(
        r#"
        WITH pruned AS (
            DELETE FROM reply_claims WHERE claimed_at < now() - interval '1 day'
        )
        INSERT INTO reply_claims (message_id) VALUES ($1)
        ON CONFLICT DO NOTHING
        RETURNING message_id
        "#,
        stored(message_id)?,
    )
    .fetch_optional(pool)
    .await
    .map_err(upstream("claim a reply"))?;
    Ok(claimed.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[sqlx::test(migrations = "./migrations")]
    async fn a_message_shows_one_call_and_a_reply_is_claimed_once(
        pool: PgPool,
    ) -> anyhow::Result<()> {
        let call = |q: &'static str| {
            let pool = &pool;
            async move {
                let id: Uuid = sqlx::query_scalar(
                    "INSERT INTO calls (thread_id, interface, question, answer, category, source, cr_version) \
                     VALUES ('1', 'discord', $1, 'a', 'layers', 'cr', '20260819') RETURNING id",
                )
                .bind(q)
                .fetch_one(pool)
                .await?;
                anyhow::Ok(CallId::new(id))
            }
        };
        let (first, second) = (call("q1").await?, call("q2").await?);
        assert_eq!(call_shown(&pool, 10).await?, None);
        record_message(&pool, 10, first).await?;
        // A second record of the same message changes nothing.
        record_message(&pool, 10, second).await?;
        record_message(&pool, 11, second).await?;
        assert_eq!(call_shown(&pool, 10).await?, Some(first));
        assert_eq!(call_shown(&pool, 11).await?, Some(second));
        // A deleted call takes its messages with it.
        sqlx::query("DELETE FROM calls WHERE id = $1")
            .bind(second.into_inner())
            .execute(&pool)
            .await?;
        assert_eq!(call_shown(&pool, 11).await?, None);
        assert!(record_message(&pool, 12, second).await.is_err());

        assert!(claim_reply(&pool, 20).await?);
        assert!(!claim_reply(&pool, 20).await?, "answered once");
        assert!(claim_reply(&pool, 21).await?);
        // Yesterday's claims are pruned by the next one.
        sqlx::query(
            "UPDATE reply_claims SET claimed_at = now() - interval '2 days' WHERE message_id = 20",
        )
        .execute(&pool)
        .await?;
        assert!(claim_reply(&pool, 22).await?);
        let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM reply_claims")
            .fetch_one(&pool)
            .await?;
        assert_eq!(left, 2);
        assert!(claim_reply(&pool, u64::MAX).await.is_err());
        Ok(())
    }
}
