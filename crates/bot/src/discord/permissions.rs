//! Whether the bot can answer a message in a channel: a reply to an answer
//! (D48) or a question asked by mention (D49). Pure.
//!
//! Both are ordinary channel messages. The bot is sent one only where it can
//! see the channel, and posts its answer with its own channel permissions,
//! which a slash command needs none of. So `/judge` works in a channel the
//! bot cannot see, and a reply to that answer sent as a message would get
//! nothing: Discord never delivers it, and the bot could not say why if it
//! did. The Reply button under the answer is an interaction too, and works
//! there.
//!
//! An answer needs all five permissions ([`Needed::ALL`]): without Embed
//! Links it would lose its citations, and without Read Message History it
//! could not be posted under the message it answers, which is all that says
//! what was asked. Lacking any, the message is not answered.
//!
//! The permissions are read in two places:
//!
//! - Off an interaction (`app_permissions`), which says them for the channel
//!   a command was used in: a line under the answer, `/help`'s paragraph,
//!   and a WARN for the operator ([`Hears::at`]).
//! - For a message, which carries none, from the server's roles, the bot's
//!   own and the channel's overwrites ([`Permissions::in_channel`]). Where
//!   the bot can still send, it says there what is missing
//!   ([`Needed::silences`]).
//!
//! What this cannot see: a private thread the bot was not added to, a voice
//! channel's chat (which may ask for more), a bot that has been timed out,
//! a bot that owns the server (it is read as its roles say, where Discord
//! grants an owner everything), and an application installed with its
//! commands alone (no bot user in the server), whose `app_permissions`
//! Discord does not document.

use judge_core::ReplyDepth;
use nonempty::NonEmpty;
use serde::{Deserialize, Deserializer, de::Error as _};

/// A set of Discord permissions: the bot's own in a channel (an
/// interaction's `app_permissions`, or [`Self::in_channel`]), a role's, or
/// one side of a channel's overwrite.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions(u64);

/// Holds every permission, whatever a channel says.
const ADMINISTRATOR: u64 = 1 << 3;

/// A role's or a member's exception to the server's permissions in one
/// channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overwrite {
    /// The role or the member. The `@everyone` role's id is the server's.
    pub id: u64,
    /// What it grants there.
    pub allow: Permissions,
    /// What it takes away there.
    pub deny: Permissions,
}

impl Permissions {
    /// The set Discord writes as `bits`.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Discord sends the set as a decimal string. `None` for anything else:
    /// what the bot may do there is then unknown, never "nothing".
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        text.parse().ok().map(Self)
    }

    const fn has(self, bit: u64) -> bool {
        self.0 & ADMINISTRATOR != 0 || self.0 & bit != 0
    }

    /// What an answer to a message needs in `place` that this set lacks, in
    /// [`Needed::ALL`]'s order.
    #[must_use]
    pub fn lacking(self, place: Place) -> Vec<Needed> {
        Needed::ALL
            .into_iter()
            .filter(|n| n.applies(place) && !self.grants(*n, place))
            .collect()
    }

    /// Whether a member with this set may send a message in `place`: Send
    /// Messages in a channel, Send Messages in Threads in a thread.
    #[must_use]
    pub const fn may_send(self, place: Place) -> bool {
        match place {
            Place::Thread => self.has(Needed::SendMessagesInThreads.bit()),
            Place::Channel | Place::Unknown => self.grants(Needed::SendMessages, place),
        }
    }

    /// Whether this set covers `needed` in `place`. Where the kind of
    /// channel is unknown, either permission to send counts: one of the
    /// two is the one that applies.
    const fn grants(self, needed: Needed, place: Place) -> bool {
        match (needed, place) {
            (Needed::SendMessages, Place::Unknown) => {
                self.has(Needed::SendMessages.bit())
                    || self.has(Needed::SendMessagesInThreads.bit())
            }
            _ => self.has(needed.bit()),
        }
    }

    /// The permissions of the member `me` in one channel of the server
    /// `guild`, as Discord works them out: the server's `roles` that
    /// everyone has (the role whose id is the server's) and that the member
    /// has (`held`), then the channel's `overwrites` in Discord's order:
    /// everyone's, the member's roles' (what any denies, then what any
    /// allows), the member's own. An administrator keeps everything. A
    /// member who cannot see the channel can do nothing in it.
    ///
    /// For a thread, `overwrites` are its channel's: a thread has none.
    #[must_use]
    pub fn in_channel(
        guild: u64,
        me: u64,
        roles: &[(u64, Self)],
        held: &[u64],
        overwrites: &[Overwrite],
    ) -> Self {
        let base = roles
            .iter()
            .filter(|(id, _)| *id == guild || held.contains(id))
            .fold(0, |all, (_, role)| all | role.0);
        if base & ADMINISTRATOR != 0 {
            return Self(base);
        }
        let over = |bits: u64, allow: u64, deny: u64| (bits & !deny) | allow;
        let of = |id: u64| overwrites.iter().find(|o| o.id == id);
        let everyone = of(guild).map_or(base, |o| over(base, o.allow.0, o.deny.0));
        let (allow, deny) = overwrites
            .iter()
            .filter(|o| o.id != guild && held.contains(&o.id))
            .fold((0, 0), |(allow, deny), o| {
                (allow | o.allow.0, deny | o.deny.0)
            });
        let by_role = over(everyone, allow, deny);
        let mine = of(me).map_or(by_role, |o| over(by_role, o.allow.0, o.deny.0));
        if mine & Needed::ViewChannels.bit() == 0 {
            Self(0)
        } else {
            Self(mine)
        }
    }
}

/// From Discord's decimal string, as a role and an overwrite carry it.
impl<'de> Deserialize<'de> for Permissions {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| D::Error::custom("permissions are a decimal string"))
    }
}

/// A permission the bot needs in a channel to answer a message there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needed {
    /// To be sent the channel's messages at all.
    ViewChannels,
    /// To post the answer in a channel.
    SendMessages,
    /// To post the answer in a thread, where [`Self::SendMessages`] has no
    /// effect.
    SendMessagesInThreads,
    /// For the citations, which are an embed.
    EmbedLinks,
    /// To post in reply to a message.
    ReadMessageHistory,
}

impl Needed {
    /// Every one, in the order the setup page lists them.
    pub const ALL: [Self; 5] = [
        Self::ViewChannels,
        Self::SendMessages,
        Self::SendMessagesInThreads,
        Self::EmbedLinks,
        Self::ReadMessageHistory,
    ];

    const fn bit(self) -> u64 {
        match self {
            Self::ViewChannels => 1 << 10,
            Self::SendMessages => 1 << 11,
            Self::EmbedLinks => 1 << 14,
            Self::ReadMessageHistory => 1 << 16,
            Self::SendMessagesInThreads => 1 << 38,
        }
    }

    /// Discord's English name for it, as the log and the docs write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ViewChannels => "View Channels",
            Self::SendMessages => "Send Messages",
            Self::SendMessagesInThreads => "Send Messages in Threads",
            Self::EmbedLinks => "Embed Links",
            Self::ReadMessageHistory => "Read Message History",
        }
    }

    /// Whether the bot can post nothing in the channel without it, not even
    /// the message that says what it lacks: it is not sent the channel's
    /// messages, or may not send there. Without one of the others it can
    /// still say so.
    #[must_use]
    pub const fn silences(self) -> bool {
        match self {
            Self::ViewChannels | Self::SendMessages | Self::SendMessagesInThreads => true,
            Self::EmbedLinks | Self::ReadMessageHistory => false,
        }
    }

    /// Whether `place` asks for it: a thread reads only the permission to
    /// send in threads, a channel only the one to send.
    const fn applies(self, place: Place) -> bool {
        !matches!(
            (self, place),
            (Self::SendMessages, Place::Thread)
                | (Self::SendMessagesInThreads, Place::Channel | Place::Unknown)
        )
    }
}

/// The kind of channel a message or an interaction came from, as far as
/// sending goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// A channel that is not a thread.
    Channel,
    /// A thread (announcement, public or private).
    Thread,
    /// Discord did not say.
    #[default]
    Unknown,
}

impl Place {
    /// From a channel object's `type`.
    #[must_use]
    pub const fn of(channel_type: Option<u64>) -> Self {
        match channel_type {
            Some(10..=12) => Self::Thread,
            Some(_) => Self::Channel,
            None => Self::Unknown,
        }
    }
}

/// How long a conversation of replies may be, on an instance that answers
/// them: a [`ReplyDepth`] above 1. Made only by [`Answered::of`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conversation(ReplyDepth);

/// Which of a channel's messages an instance answers, where it answers
/// messages at all (`DISCORD_MENTIONS`): a question asked by mention
/// always, and a reply sent as a message where replies are on. One that
/// answers no message has none of these, and takes replies through the
/// Reply button alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answered {
    /// Questions asked by mention.
    Mentions,
    /// Those, and replies to its answers (`JUDGE_REPLY_DEPTH` above 1).
    Both(Conversation),
}

impl Answered {
    /// For an instance whose conversations hold `depth` calls and that
    /// answers messages or not. `None` when it answers none.
    #[must_use]
    pub const fn of(depth: ReplyDepth, messages: bool) -> Option<Self> {
        match (messages, depth.enabled()) {
            (true, true) => Some(Self::Both(Conversation(depth))),
            (true, false) => Some(Self::Mentions),
            (false, _) => None,
        }
    }

    /// How long a conversation may be, where a reply sent as a message is
    /// answered.
    #[must_use]
    pub const fn replies(self) -> Option<ReplyDepth> {
        match self {
            Self::Both(Conversation(depth)) => Some(depth),
            Self::Mentions => None,
        }
    }
}

/// What to say about messages to the bot where an interaction came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hears {
    /// The instance answers none.
    Off,
    /// It answers these, and nothing says it could not here.
    On(Answered),
    /// It answers these, but would not answer one here: what the bot lacks
    /// here, all of it, so that one change to its role covers it.
    NotHere(Answered, NonEmpty<Needed>),
}

impl Hears {
    /// For an interaction used in a server (`in_server`) in `place`, where
    /// the bot holds `granted`. Outside a server, and where Discord did not
    /// say what the bot holds, nothing is claimed about the place.
    #[must_use]
    pub fn at(
        answered: Option<Answered>,
        in_server: bool,
        granted: Option<Permissions>,
        place: Place,
    ) -> Self {
        let Some(answered) = answered else {
            return Self::Off;
        };
        let lacking = match granted {
            Some(granted) if in_server => granted.lacking(place),
            _ => vec![],
        };
        NonEmpty::from_vec(lacking).map_or(Self::On(answered), |lacking| {
            Self::NotHere(answered, lacking)
        })
    }

    /// Whether the instance answers messages anywhere: what it is sent by
    /// Discord depends on that, not on this channel.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// What is answered elsewhere and the permissions missing here, when a
    /// message here would go unanswered.
    #[must_use]
    pub const fn unanswered(&self) -> Option<(Answered, &NonEmpty<Needed>)> {
        match self {
            Self::NotHere(answered, lacking) => Some((*answered, lacking)),
            Self::Off | Self::On(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The five, as the install link's `permissions=274877991936`.
    const ALL_FIVE: u64 = 274_877_991_936;

    fn depth(n: &str) -> ReplyDepth {
        ReplyDepth::parse(Some(n)).unwrap_or(ReplyDepth::OFF)
    }

    fn without(n: Needed) -> Permissions {
        Permissions::from_bits(ALL_FIVE & !n.bit())
    }

    #[test]
    fn the_five_are_the_install_links_number() {
        let sum: u64 = Needed::ALL.into_iter().map(Needed::bit).sum();
        assert_eq!(sum, ALL_FIVE);
        for place in [Place::Channel, Place::Thread, Place::Unknown] {
            assert_eq!(Permissions::from_bits(ALL_FIVE).lacking(place), vec![]);
        }
    }

    #[test]
    fn a_thread_reads_only_the_permission_to_send_in_threads() {
        // Sending in a channel is one permission, in a thread another.
        assert_eq!(
            without(Needed::SendMessages).lacking(Place::Channel),
            vec![Needed::SendMessages]
        );
        assert_eq!(without(Needed::SendMessages).lacking(Place::Thread), vec![]);
        assert_eq!(
            without(Needed::SendMessagesInThreads).lacking(Place::Thread),
            vec![Needed::SendMessagesInThreads]
        );
        assert_eq!(
            without(Needed::SendMessagesInThreads).lacking(Place::Channel),
            vec![]
        );
        // Unknown: either one is taken as the one that applies.
        assert_eq!(
            without(Needed::SendMessages).lacking(Place::Unknown),
            vec![]
        );
        assert_eq!(
            without(Needed::SendMessagesInThreads).lacking(Place::Unknown),
            vec![]
        );
        let neither = Permissions::from_bits(
            ALL_FIVE & !Needed::SendMessages.bit() & !Needed::SendMessagesInThreads.bit(),
        );
        assert_eq!(neither.lacking(Place::Unknown), vec![Needed::SendMessages]);
        assert_eq!(Place::of(Some(0)), Place::Channel);
        assert_eq!(Place::of(Some(5)), Place::Channel);
        for thread in [10, 11, 12] {
            assert_eq!(Place::of(Some(thread)), Place::Thread);
        }
        assert_eq!(Place::of(None), Place::Unknown);
    }

    #[test]
    fn what_is_missing_is_listed_in_order() {
        // A bot with no permissions of its own in a channel it cannot see.
        assert_eq!(
            Permissions::from_bits(0).lacking(Place::Channel),
            vec![
                Needed::ViewChannels,
                Needed::SendMessages,
                Needed::EmbedLinks,
                Needed::ReadMessageHistory
            ]
        );
        assert_eq!(
            without(Needed::ReadMessageHistory).lacking(Place::Channel),
            vec![Needed::ReadMessageHistory]
        );
        // An administrator holds them all, whatever the bits say.
        assert_eq!(
            Permissions::from_bits(ADMINISTRATOR).lacking(Place::Thread),
            vec![]
        );
    }

    #[test]
    fn the_set_is_read_from_discords_string() {
        assert_eq!(
            Permissions::parse("274877991936"),
            Some(Permissions::from_bits(ALL_FIVE))
        );
        assert_eq!(Permissions::parse("0"), Some(Permissions::from_bits(0)));
        // Unknown, not "nothing": no claim is made from it.
        for bad in ["", "-1", "0x10", "many", "99999999999999999999999999"] {
            assert_eq!(Permissions::parse(bad), None, "{bad}");
        }
        assert_eq!(
            serde_json::from_str::<Permissions>("\"3072\"").ok(),
            Some(Permissions::from_bits(3072))
        );
        for bad in ["3072", "\"many\"", "null"] {
            assert!(serde_json::from_str::<Permissions>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_instance_answers_messages_or_none() {
        // Messages off: none, replies on or off (those go through the
        // Reply button).
        assert_eq!(Answered::of(depth("1"), false), None);
        assert_eq!(Answered::of(depth("3"), false), None);
        assert_eq!(Answered::of(depth("1"), true), Some(Answered::Mentions));
        let both = Answered::of(depth("3"), true);
        assert!(matches!(both, Some(Answered::Both(_))));
        assert_eq!(both.map(Answered::replies), Some(Some(depth("3"))));
        assert_eq!(Answered::Mentions.replies(), None);
    }

    #[test]
    fn a_place_is_called_unanswerable_only_on_what_discord_said() {
        let none = Some(Permissions::from_bits(0));
        let replies = Answered::of(depth("3"), true);
        // No messages answered: nothing to say, whatever the channel.
        assert_eq!(
            Hears::at(Answered::of(depth("3"), false), true, none, Place::Channel),
            Hears::Off
        );
        assert!(!Hears::Off.enabled());
        // On, and the bot can neither see the channel nor send in it.
        let here = Hears::at(replies, true, none, Place::Channel);
        assert_eq!(here.unanswered().map(|(_, lacking)| lacking.len()), Some(4));
        assert!(here.enabled());
        // The same for an instance that answers mentions alone.
        let mentions = Hears::at(Some(Answered::Mentions), true, none, Place::Channel);
        assert_eq!(
            mentions.unanswered().map(|(answered, _)| answered),
            Some(Answered::Mentions)
        );
        // On, and nothing is known against the place.
        let on = replies.map_or(Hears::Off, Hears::On);
        assert!(on.enabled());
        assert_eq!(
            Hears::at(
                replies,
                true,
                Some(Permissions::from_bits(ALL_FIVE)),
                Place::Thread
            ),
            on
        );
        assert_eq!(Hears::at(replies, true, None, Place::Channel), on);
        // Outside a server there is no channel to speak of.
        assert_eq!(Hears::at(replies, false, none, Place::Channel), on);
        assert_eq!(on.unanswered(), None);
    }

    /// An answer needs all five: one without its citations, or posted where
    /// nothing says what was asked, is not posted. The bot can say so in
    /// the channel when it may still send there.
    #[test]
    fn a_message_is_unanswerable_without_any_of_the_five() {
        let both = Permissions::from_bits(
            ALL_FIVE & !Needed::EmbedLinks.bit() & !Needed::ReadMessageHistory.bit(),
        );
        let at = Hears::at(
            Answered::of(depth("3"), true),
            true,
            Some(both),
            Place::Channel,
        );
        let lacking = at
            .unanswered()
            .map(|(_, l)| l.iter().copied().collect::<Vec<_>>());
        assert_eq!(
            lacking,
            Some(vec![Needed::EmbedLinks, Needed::ReadMessageHistory])
        );
        for n in Needed::ALL {
            assert_eq!(
                n.silences(),
                !matches!(n, Needed::EmbedLinks | Needed::ReadMessageHistory)
            );
        }
    }

    /// Discord's order: the server's roles, then the channel's overwrites
    /// for everyone, for the member's roles, for the member.
    #[test]
    fn a_channels_permissions_are_worked_out_as_discord_does() {
        const GUILD: u64 = 400;
        const ME: u64 = 42;
        const BOT_ROLE: u64 = 900;
        const OTHER_ROLE: u64 = 901;
        let all = Permissions::from_bits(ALL_FIVE);
        let none = Permissions::from_bits(0);
        let bit = |n: Needed| Permissions::from_bits(n.bit());
        let ow = |id, allow, deny| Overwrite { id, allow, deny };
        let lacking = |roles: &[(u64, Permissions)], overwrites: &[Overwrite]| {
            Permissions::in_channel(GUILD, ME, roles, &[BOT_ROLE], overwrites)
                .lacking(Place::Channel)
        };
        // From the bot's role alone, or from everyone's.
        assert_eq!(lacking(&[(GUILD, none), (BOT_ROLE, all)], &[]), vec![]);
        assert_eq!(lacking(&[(GUILD, all)], &[]), vec![]);
        // A role the bot does not hold grants it nothing.
        assert_eq!(
            lacking(&[(GUILD, none), (OTHER_ROLE, all)], &[]).len(),
            4,
            "nothing is held"
        );
        // The channel denies everyone history; the bot's role is not
        // excepted, so it lacks it.
        let roles = [(GUILD, all), (BOT_ROLE, none)];
        let deny_history = ow(GUILD, none, bit(Needed::ReadMessageHistory));
        assert_eq!(
            lacking(&roles, &[deny_history]),
            vec![Needed::ReadMessageHistory]
        );
        // The bot's role is allowed it there: a role's overwrite comes
        // after everyone's.
        let allow_role = ow(BOT_ROLE, bit(Needed::ReadMessageHistory), none);
        assert_eq!(lacking(&roles, &[deny_history, allow_role]), vec![]);
        // Another role's overwrite is not the bot's.
        let allow_other = ow(OTHER_ROLE, bit(Needed::ReadMessageHistory), none);
        assert_eq!(
            lacking(&roles, &[deny_history, allow_other]),
            vec![Needed::ReadMessageHistory]
        );
        // The member's own overwrite comes last, and wins either way.
        let deny_me = ow(ME, none, bit(Needed::EmbedLinks));
        assert_eq!(
            lacking(&roles, &[deny_history, allow_role, deny_me]),
            vec![Needed::EmbedLinks]
        );
        let allow_me = ow(ME, bit(Needed::ReadMessageHistory), none);
        assert_eq!(lacking(&roles, &[deny_history, allow_me]), vec![]);
        // A channel the bot cannot see: it can do nothing there, whatever
        // else it holds.
        let hidden = ow(GUILD, none, bit(Needed::ViewChannels));
        assert_eq!(lacking(&roles, &[hidden]).len(), 4);
        // Among the bot's roles, what one is allowed there holds against
        // what another is denied.
        let roles = [(GUILD, all), (BOT_ROLE, none), (OTHER_ROLE, none)];
        let two = |overwrites: &[Overwrite]| {
            Permissions::in_channel(GUILD, ME, &roles, &[BOT_ROLE, OTHER_ROLE], overwrites)
                .lacking(Place::Channel)
        };
        let deny_role = ow(BOT_ROLE, none, bit(Needed::EmbedLinks));
        let allow_role = ow(OTHER_ROLE, bit(Needed::EmbedLinks), none);
        assert_eq!(two(&[deny_role]), vec![Needed::EmbedLinks]);
        assert_eq!(two(&[deny_role, allow_role]), vec![]);
        assert_eq!(two(&[allow_role, deny_role]), vec![]);
        // What the channel allows everyone, the bot has there.
        let allow_all = ow(GUILD, all, none);
        assert_eq!(lacking(&[(GUILD, none)], &[allow_all]), vec![]);
        // An administrator is denied nothing by a channel.
        let admin = [
            (GUILD, none),
            (BOT_ROLE, Permissions::from_bits(ADMINISTRATOR)),
        ];
        assert_eq!(lacking(&admin, &[hidden, deny_me]), vec![]);
    }
}
