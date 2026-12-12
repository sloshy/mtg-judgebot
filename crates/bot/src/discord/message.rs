//! A Discord message the bot answers, read from a `MESSAGE_CREATE`: a reply
//! to one of the bot's own messages, or a message that mentions the bot
//! (a question asked by mention, D49). By a person, in a server. Pure:
//! which call a message shows, whether a reply may be made and the answer
//! are [`super::Data`]'s.
//!
//! The bot identifies with `GUILD_MESSAGES` only where it answers messages
//! (`DISCORD_MENTIONS`), so otherwise no message ever reaches here, and a
//! reply goes through the Reply button ([`super::reply_form`]). Without the
//! privileged message-content intent Discord sends a message's text only
//! when the message mentions the bot. A reply mentions the author it replies
//! to unless the replier switches that off, so most replies arrive with
//! their text; one that arrives empty is still a reply, and is told how to
//! be read ([`Heard::text`] is then empty). A message that names the bot
//! always arrives with its text.

use judge_core::CallId;

use super::{
    ids::ButtonAction,
    wire::{Author, ChannelId, DEFAULT, GuildId, IncomingMessage, MessageId, REPLY, UserId},
};

/// A message the bot may answer: it replies to one of the bot's messages,
/// names the bot, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    /// The message itself: what the answer is posted in reply to, and what
    /// is claimed so it is answered once.
    pub message: MessageId,
    /// The server it was sent in.
    pub guild: GuildId,
    /// Where it was sent, and where the answer goes. Also the thread the
    /// call is stored under, as for `/judge`.
    pub channel: ChannelId,
    /// Who wrote it: the asker, whoever asked the original.
    pub author: Author,
    /// The bot's message it replies to, when it replies to one.
    pub reply: Option<RepliedTo>,
    /// Whether its text names the bot (`<@id>` written in it, and read by
    /// Discord as a mention): a question asked by mention. The ping a reply
    /// gives the author it replies to is not that: it is in the message's
    /// `mentions`, not in its text. Nor is `<@id>` written as code (between
    /// backticks), which Discord reads no mention in.
    pub mentioned: bool,
    /// What it says, without any mention of the bot, trimmed. Empty when
    /// Discord withheld the text.
    pub text: String,
}

/// The bot's message a reply was made to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepliedTo {
    /// That message.
    pub to: MessageId,
    /// The call its buttons name, when it has them (an answer's rating
    /// buttons, or the Reply button of a reply's answer): an answer posted
    /// before the bot recorded which call each message shows is found this
    /// way.
    pub rated: Option<CallId>,
}

/// Whether a `MESSAGE_CREATE`'s `d` could be a reply to anyone: its type is
/// [`REPLY`] and it carries the message replied to.
#[must_use]
pub fn may_be_reply(raw: &serde_json::Value) -> bool {
    raw.get("type").and_then(serde_json::Value::as_u64) == Some(u64::from(REPLY))
        && raw
            .get("referenced_message")
            .is_some_and(serde_json::Value::is_object)
}

/// Whether a `MESSAGE_CREATE`'s `d` could be for the bot (`me`): a reply to
/// anyone ([`may_be_reply`]), or a message whose `mentions` list the bot. A
/// cheap look before a task is spawned for it: with the message intent the
/// bot is sent every message of every channel it can see, and all but a few
/// are neither.
#[must_use]
pub fn may_concern(raw: &serde_json::Value, me: UserId) -> bool {
    let me = me.to_string();
    may_be_reply(raw)
        || raw
            .get("mentions")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|mentions| {
                mentions
                    .iter()
                    .any(|m| m.get("id").and_then(serde_json::Value::as_str) == Some(&me))
            })
}

/// `message` as one the bot (`me`) may answer, or `None` for anything else:
/// written by a bot or a webhook, sent outside a server, of another kind
/// than a plain message or a reply, or neither replying to a message of the
/// bot's nor naming it.
#[must_use]
pub fn hear(message: IncomingMessage, me: UserId) -> Option<Heard> {
    if !matches!(message.kind, DEFAULT | REPLY) || message.author.bot {
        return None;
    }
    let guild = message.guild_id?;
    // A reply to someone else's message, or to one that is gone, replies to
    // none of the bot's.
    let reply = message
        .referenced_message
        .filter(|to| message.kind == REPLY && to.author.id == me)
        .map(|to| RepliedTo {
            to: to.id,
            rated: to
                .custom_ids()
                .into_iter()
                .find_map(|id| match ButtonAction::parse(id) {
                    // An answer's rating buttons, or the Reply button a
                    // reply's answer carries alone.
                    Ok(ButtonAction::Rate { call, .. } | ButtonAction::Reply { call }) => {
                        Some(call)
                    }
                    _ => None,
                }),
        });
    let mentioned = names(&outside_code(&message.content), me)
        && message.mentions.iter().any(|user| user.id == me);
    if reply.is_none() && !mentioned {
        return None;
    }
    Some(Heard {
        message: message.id,
        guild,
        channel: message.channel_id,
        author: message.author,
        reply,
        mentioned,
        text: without_mention(&message.content, me),
    })
}

/// Whether `text` names `me`: `<@id>`, or the older `<@!id>`.
fn names(text: &str, me: UserId) -> bool {
    text.contains(&format!("<@{me}>")) || text.contains(&format!("<@!{me}>"))
}

/// `text` without what is written as code: between two runs of backticks of
/// the same length (a span or a block), as Discord's Markdown reads it. A
/// run that is never closed is ordinary text. Discord reads no mention
/// inside code, and a reply lists the bot in its `mentions` for the ping
/// alone, so the list cannot tell the two apart.
fn outside_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let (before, from) = rest.split_at(open);
        let ticks = from.len() - from.trim_start_matches('`').len();
        let (fence, after) = from.split_at(ticks);
        out.push_str(before);
        if let Some(close) = after.find(fence) {
            rest = after.get(close + ticks..).unwrap_or_default();
        } else {
            out.push_str(fence);
            rest = after;
        }
    }
    out.push_str(rest);
    out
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
            (
                h.message.get(),
                h.channel.get(),
                h.reply.map(|r| r.to.get())
            ),
            (200, 300, Some(100))
        );
        assert!(h.mentioned, "its text names the bot");
        assert_eq!((h.author.id.get(), h.author.name.as_str()), (7, "urza"));
        assert_eq!(
            h.reply.and_then(|r| r.rated),
            Some(CallId::new(CALL.parse()?))
        );
        assert_eq!(h.text, "are you sure?");
        // The older mention form is taken out too.
        let h = heard(reply("<@!42> why"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.text, "why");
        // Text Discord withheld (the mention switched off, no intent).
        let h = heard(reply(""))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!((h.text.as_str(), h.mentioned), ("", false));
        // The ping a reply gives is not the text naming the bot.
        let h = heard(reply("why?"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert!(!h.mentioned && h.reply.is_some());
        Ok(())
    }

    /// A reply to a reply's answer has no rating buttons to read: the
    /// record of which call the message shows is all there is.
    #[test]
    fn a_message_without_rating_buttons_names_no_call() -> anyhow::Result<()> {
        let mut v = reply("and then?");
        set(&mut v, "/referenced_message/components", json!([]));
        let h = heard(v)?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.reply.map(|r| r.rated), Some(None));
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
        assert_eq!(heard(v)?.and_then(|h| h.reply).map(|r| r.rated), Some(None));
        // A reply's answer has the Reply button alone, and it names the call.
        let mut v = reply("and then?");
        set(
            &mut v,
            "/referenced_message/components",
            json!([{ "type": 1, "components": [
                { "type": 2, "custom_id": format!("reply:{CALL}") },
            ]}]),
        );
        assert_eq!(
            heard(v)?.and_then(|h| h.reply).and_then(|r| r.rated),
            Some(CallId::new(CALL.parse()?))
        );
        Ok(())
    }

    #[test]
    fn everything_else_is_not_heard() -> anyhow::Result<()> {
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut v = reply("why?");
            edit(&mut v);
            heard(v)
        };
        // An ordinary message whose text does not name the bot, even with
        // the bot in its `mentions`.
        assert_eq!(with(&|v| set(v, "/type", json!(0)))?, None);
        // Not a plain message or a reply: a pin notice, say.
        assert_eq!(
            with(&|v| {
                set(v, "/type", json!(6));
                set(v, "/content", json!("<@42> why?"));
            })?,
            None
        );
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

    /// A question asked by mention: a message whose text names the bot,
    /// wherever it is and whatever it replies to.
    #[test]
    fn a_message_that_names_the_bot_is_heard_as_a_question() -> anyhow::Result<()> {
        let plain = |content: &str| {
            let mut v = reply(content);
            set(&mut v, "/type", json!(0));
            if let Some(o) = v.as_object_mut() {
                o.remove("referenced_message");
                o.remove("message_reference");
            }
            v
        };
        let h =
            heard(plain("<@42> does lifelink stack?"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(
            (h.text.as_str(), h.mentioned, h.reply),
            ("does lifelink stack?", true, None)
        );
        assert_eq!(
            (h.message.get(), h.guild.get(), h.channel.get()),
            (200, 400, 300)
        );
        // The mention may be anywhere, and alone.
        let h = heard(plain("does it <@!42> ?"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(h.text, "does it   ?");
        let h = heard(plain("<@42>"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!((h.text.as_str(), h.mentioned), ("", true));
        // Naming someone else is not naming the bot.
        assert_eq!(heard(plain("<@43> does lifelink stack?"))?, None);
        // Nor is its id written where Discord reads no mention (a code
        // block): the text has it, the message's `mentions` do not.
        let mut quoted = plain("`<@42>` is how you ask");
        set(&mut quoted, "/mentions", json!([]));
        assert_eq!(heard(quoted)?, None);
        let mut quoted = reply("`<@42>` is how you ask");
        set(&mut quoted, "/mentions", json!([{ "id": "8" }]));
        assert_eq!(
            heard(quoted)?.map(|h| (h.mentioned, h.reply.is_some())),
            Some((false, true)),
            "still a reply to the bot's message"
        );
        // A reply pings the bot, so its `mentions` list the bot whatever
        // the text says: the id written as code is still not a mention.
        for code in [
            "`<@42>` is how you ask",
            "``<@42>`` is how you ask",
            "like this:\n```\n<@42> does it stack?\n```",
        ] {
            assert_eq!(
                heard(reply(code))?.map(|h| h.mentioned),
                Some(false),
                "{code}"
            );
        }
        // Beside code, or after a backtick nothing closes, it is one.
        for named in ["`/judge` or <@42> does it stack?", "it's 5` long <@42> ok?"] {
            assert_eq!(
                heard(reply(named))?.map(|h| h.mentioned),
                Some(true),
                "{named}"
            );
        }
        // In a reply to someone else's message it is a question, not a
        // reply; in a reply to the bot's it is both, for the caller to pick.
        let mut other = reply("<@42> is that right?");
        set(&mut other, "/referenced_message/author/id", json!("8"));
        let h = heard(other)?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert_eq!(
            (h.mentioned, h.reply, h.text.as_str()),
            (true, None, "is that right?")
        );
        let h = heard(reply("<@42> and then?"))?.ok_or_else(|| anyhow::anyhow!("heard"))?;
        assert!(h.mentioned && h.reply.is_some());
        // A bot's mention, or one outside a server, is not heard.
        let mut bot = plain("<@42> hi");
        set(&mut bot, "/author/bot", json!(true));
        assert_eq!(heard(bot)?, None);
        let mut direct = plain("<@42> hi");
        if let Some(o) = direct.as_object_mut() {
            o.remove("guild_id");
        }
        assert_eq!(heard(direct)?, None);
        // The look before a task is spawned: the bot is in `mentions`.
        assert!(may_concern(&plain("<@42> hi"), me()));
        assert!(may_concern(&reply("why?"), me()));
        let mut unnamed = plain("hi");
        set(&mut unnamed, "/mentions", json!([{ "id": "43" }]));
        assert!(!may_concern(&unnamed, me()));
        set(&mut unnamed, "/mentions", json!(null));
        assert!(!may_concern(&unnamed, me()));
        Ok(())
    }
}
