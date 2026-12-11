//! A native Discord reply, read from a `MESSAGE_CREATE`: is it a reply to
//! one of the bot's own messages, by a person, and what does it say? Pure:
//! which call the message shows, whether the reply may be made and the
//! answer are [`super::Data`]'s.
//!
//! The bot identifies with `GUILD_MESSAGES` only when replies are on
//! (`JUDGE_REPLY_DEPTH`), so with replies off no message ever reaches here.
//! Without the privileged message-content intent Discord sends a message's
//! text only when the message mentions the bot. A reply mentions the author
//! it replies to unless the replier switches that off, so most replies
//! arrive with their text; one that arrives empty is still a reply, and is
//! told how to be read ([`Heard::text`] is then empty).

use judge_core::CallId;

use super::{
    ids::ButtonAction,
    wire::{Author, ChannelId, IncomingMessage, MessageId, REPLY, UserId},
};

/// A reply to one of the bot's messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    /// The reply itself: what the answer is posted in reply to, and what is
    /// claimed so it is answered once.
    pub message: MessageId,
    /// Where it was sent, and where the answer goes. Also the thread the
    /// call is stored under, as for `/judge`.
    pub channel: ChannelId,
    /// Who replied: the reply's asker, whoever asked the original.
    pub author: Author,
    /// The bot's message replied to.
    pub to: MessageId,
    /// The call that message's rating buttons name, when it has them: an
    /// answer posted before the bot recorded which call each message shows
    /// is found this way.
    pub rated: Option<CallId>,
    /// What it says, without any mention of the bot, trimmed. Empty when
    /// Discord withheld the text.
    pub text: String,
}

/// Whether a `MESSAGE_CREATE`'s `d` could be a reply to anyone: its type is
/// [`REPLY`] and it carries the message replied to. A cheap look before a
/// task is spawned for it: with the message intent the bot is sent every
/// message of every channel it can see, and all but a few are not replies.
#[must_use]
pub fn may_be_reply(raw: &serde_json::Value) -> bool {
    raw.get("type").and_then(serde_json::Value::as_u64) == Some(u64::from(REPLY))
        && raw
            .get("referenced_message")
            .is_some_and(serde_json::Value::is_object)
}

/// `message` as a reply to a message of the bot's (`me`), or `None` for
/// anything else: not a reply, written by a bot or a webhook, sent outside
/// a server, or replying to someone else's message or one that is gone.
#[must_use]
pub fn hear(message: IncomingMessage, me: UserId) -> Option<Heard> {
    if message.kind != REPLY || message.author.bot || message.guild_id.is_none() {
        return None;
    }
    let to = message.referenced_message?;
    if to.author.id != me {
        return None;
    }
    let rated = to
        .custom_ids()
        .into_iter()
        .find_map(|id| match ButtonAction::parse(id) {
            Ok(ButtonAction::Rate { call, .. }) => Some(call),
            _ => None,
        });
    Some(Heard {
        message: message.id,
        channel: message.channel_id,
        author: message.author,
        to: to.id,
        rated,
        text: without_mention(&message.content, me),
    })
}

/// `text` with every mention of `me` (`<@id>`, or the older `<@!id>`) taken
/// out, and trimmed: "@judgebot are you sure?" asks "are you sure?".
fn without_mention(text: &str, me: UserId) -> String {
    text.replace(&format!("<@{me}>"), " ")
        .replace(&format!("<@!{me}>"), " ")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::num::NonZeroU64;

    const CALL: &str = "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e";

    fn me() -> UserId {
        UserId::new(NonZeroU64::MIN.saturating_add(41))
    }

    /// A reply by user 7 to the bot's message 100, in a server.
    fn reply(content: &str) -> Value {
        json!({
            "id": "200",
            "channel_id": "300",
            "guild_id": "400",
            "type": 19,
            "content": content,
            "author": { "id": "7", "username": "urza", "global_name": "Urza", "bot": false },
            "mentions": [{ "id": "42", "username": "judgebot" }],
            "message_reference": { "message_id": "100", "channel_id": "300" },
            "referenced_message": {
                "id": "100",
                "author": { "id": "42", "username": "judgebot", "bot": true },
                "content": "<@9> asked: does lifelink stack?\n\nNo.",
                "components": [{
                    "type": 1,
                    "components": [
                        { "type": 2, "style": 4, "label": "Incorrect", "custom_id": format!("rate:{CALL}:1") },
                        { "type": 2, "style": 3, "label": "Correct", "custom_id": format!("rate:{CALL}:3") },
                    ],
                }],
            },
        })
    }

    /// Set the value at JSON pointer `at` (an existing key) to `to`.
    fn set(v: &mut Value, at: &str, to: Value) {
        if let Some(slot) = v.pointer_mut(at) {
            *slot = to;
        }
    }

    fn heard(v: Value) -> anyhow::Result<Option<Heard>> {
        Ok(hear(IncomingMessage::from_value(v)?, me()))
    }

    #[test]
    fn a_reply_to_the_bots_answer_is_heard_with_its_call() -> anyhow::Result<()> {
        let h = heard(reply("  are you sure? <@42> "))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(
            (h.message.get(), h.channel.get(), h.to.get()),
            (200, 300, 100)
        );
        assert_eq!((h.author.id.get(), h.author.name.as_str()), (7, "urza"));
        assert_eq!(h.rated, Some(CallId::new(CALL.parse()?)));
        assert_eq!(h.text, "are you sure?");
        // The older mention form is taken out too.
        let h = heard(reply("<@!42> why"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.text, "why");
        // Text Discord withheld (the mention switched off, no intent).
        let h = heard(reply(""))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.text, "");
        Ok(())
    }

    /// A reply to a reply's answer has no rating buttons to read: the
    /// record of which call the message shows is all there is.
    #[test]
    fn a_message_without_rating_buttons_names_no_call() -> anyhow::Result<()> {
        let mut v = reply("and then?");
        set(&mut v, "/referenced_message/components", json!([]));
        let h = heard(v)?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.rated, None);
        // Buttons that are not rating buttons name none either.
        let mut v = reply("and then?");
        set(
            &mut v,
            "/referenced_message/components",
            json!([{ "type": 1, "components": [
                { "type": 2, "custom_id": "retry:9:c:abc" },
                { "type": 2, "custom_id": "not a button of ours" },
            ]}]),
        );
        assert_eq!(heard(v)?.and_then(|h| h.rated), None);
        Ok(())
    }

    #[test]
    fn everything_else_is_not_heard() -> anyhow::Result<()> {
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut v = reply("why?");
            edit(&mut v);
            heard(v)
        };
        // An ordinary message, even one that mentions the bot.
        assert_eq!(with(&|v| set(v, "/type", json!(0)))?, None);
        // Another bot, or a webhook, replying.
        assert_eq!(with(&|v| set(v, "/author/bot", json!(true)))?, None);
        // Outside a server.
        assert_eq!(
            with(&|v| {
                if let Some(o) = v.as_object_mut() {
                    o.remove("guild_id");
                }
            })?,
            None
        );
        // A reply to someone else's message.
        assert_eq!(
            with(&|v| set(v, "/referenced_message/author/id", json!("8")))?,
            None
        );
        // A reply to a message that has since been deleted.
        assert_eq!(with(&|v| set(v, "/referenced_message", Value::Null))?, None);
        assert_eq!(
            with(&|v| {
                if let Some(o) = v.as_object_mut() {
                    o.remove("referenced_message");
                }
            })?,
            None
        );
        // Not a message at all.
        assert!(IncomingMessage::from_value(json!({ "id": "1" })).is_err());
        // The look before a task is spawned agrees with the reading.
        assert!(may_be_reply(&reply("why?")));
        let mut plain = reply("why?");
        set(&mut plain, "/type", json!(0));
        assert!(!may_be_reply(&plain));
        let mut gone = reply("why?");
        set(&mut gone, "/referenced_message", Value::Null);
        assert!(!may_be_reply(&gone));
        assert!(!may_be_reply(&json!({ "id": "1" })));
        Ok(())
    }
}
