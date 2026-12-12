//! Whether a reply to an answer could be answered where a command was used.
//! Pure: read off the interaction, no request.
//!
//! A reply is an ordinary channel message (D48). The bot is sent it only
//! where it can see the channel, and posts its answer with its own channel
//! permissions, which a slash command needs none of. So `/judge` works in a
//! channel the bot cannot see, and a reply to that answer would get nothing:
//! Discord never delivers it, and the bot could not say why if it did.
//! Every interaction carries the bot's permissions where it was used
//! (`app_permissions`), which is enough to say so at the time: a line under
//! the answer, `/help`'s paragraph, and a WARN for the operator.
//!
//! Two of the five permissions decide whether a reply is answered at all:
//! seeing the channel and sending in it ([`Needed::blocks`]). Without the
//! other two it is answered with less (no citations without Embed Links,
//! not under the reply without Read Message History), which is the
//! operator's to know and not a member's.
//!
//! What this cannot see: a permission changed after the answer was posted, a
//! private thread the bot was not added to, a voice channel's chat (which
//! may ask for more), and an application installed with its commands alone
//! (no bot user in the server), whose `app_permissions` Discord does not
//! document.

use judge_core::ReplyDepth;
use nonempty::NonEmpty;

/// A set of Discord permissions, as an interaction's `app_permissions`: the
/// bot's own, in the channel the interaction came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions(u64);

/// Holds every permission, whatever a channel says.
const ADMINISTRATOR: u64 = 1 << 3;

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

    /// What a reply's answer needs in `place` that this set lacks, in
    /// [`Needed::ALL`]'s order.
    #[must_use]
    pub fn lacking(self, place: Place) -> Vec<Needed> {
        Needed::ALL
            .into_iter()
            .filter(|n| n.applies(place) && !self.grants(*n, place))
            .collect()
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
}

/// A permission the bot needs in a channel to answer a reply there.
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

    /// Whether a reply goes unanswered without it: the bot is not sent the
    /// reply, or cannot post. Without the others the reply is answered, with
    /// less.
    #[must_use]
    pub const fn blocks(self) -> bool {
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

/// The kind of channel an interaction came from, as far as sending goes.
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

/// What to say about replying where an interaction came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replies {
    /// The instance answers none (`JUDGE_REPLY_DEPTH` 1).
    Off,
    /// It answers them, and nothing says it could not here.
    On {
        /// How many calls a conversation may hold.
        depth: ReplyDepth,
        /// What the bot lacks here that a reply is answered without
        /// (permissions that do not [`Needed::blocks`]). Empty as a rule.
        lesser: Vec<Needed>,
    },
    /// It answers them, but would not answer one here. Everything the bot
    /// lacks here, so that one change to its role covers it.
    NotHere(NonEmpty<Needed>),
}

impl Replies {
    /// For an interaction used in a server (`in_server`) in `place`, where
    /// the bot holds `granted`. Outside a server, and where Discord did not
    /// say what the bot holds, nothing is claimed about the place.
    #[must_use]
    pub fn at(
        depth: ReplyDepth,
        in_server: bool,
        granted: Option<Permissions>,
        place: Place,
    ) -> Self {
        if !depth.enabled() {
            return Self::Off;
        }
        let lacking = match granted {
            Some(granted) if in_server => granted.lacking(place),
            _ => vec![],
        };
        if lacking.iter().any(|n| n.blocks()) {
            NonEmpty::from_vec(lacking).map_or(
                Self::On {
                    depth,
                    lesser: vec![],
                },
                Self::NotHere,
            )
        } else {
            Self::On {
                depth,
                lesser: lacking,
            }
        }
    }

    /// Whether the instance answers replies anywhere: what it is sent by
    /// Discord depends on that, not on this channel.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// The permissions missing here, when a reply would go unanswered.
    #[must_use]
    pub const fn unanswered(&self) -> Option<&NonEmpty<Needed>> {
        match self {
            Self::NotHere(lacking) => Some(lacking),
            Self::Off | Self::On { .. } => None,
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
    }

    #[test]
    fn a_place_is_called_unanswerable_only_on_what_discord_said() {
        let none = Some(Permissions::from_bits(0));
        let on = |lesser: Vec<Needed>| Replies::On {
            depth: depth("3"),
            lesser,
        };
        // Replies off: nothing to say, whatever the channel.
        assert_eq!(
            Replies::at(depth("1"), true, none, Place::Channel),
            Replies::Off
        );
        assert!(!Replies::Off.enabled());
        // On, and the bot can neither see the channel nor send in it.
        let here = Replies::at(depth("3"), true, none, Place::Channel);
        assert_eq!(here.unanswered().map(NonEmpty::len), Some(4));
        assert!(here.enabled());
        // On, and nothing is known against the place.
        assert_eq!(
            Replies::at(
                depth("3"),
                true,
                Some(Permissions::from_bits(ALL_FIVE)),
                Place::Thread
            ),
            on(vec![])
        );
        assert_eq!(
            Replies::at(depth("3"), true, None, Place::Channel),
            on(vec![])
        );
        // Outside a server there is no channel to speak of.
        assert_eq!(
            Replies::at(depth("3"), false, none, Place::Channel),
            on(vec![])
        );
        assert_eq!(on(vec![]).unanswered(), None);
    }

    /// A reply is answered without Embed Links (no citations) and without
    /// Read Message History (not under the reply): that is not "cannot".
    #[test]
    fn a_reply_answered_with_less_is_not_called_unanswerable() {
        let both = Permissions::from_bits(
            ALL_FIVE & !Needed::EmbedLinks.bit() & !Needed::ReadMessageHistory.bit(),
        );
        let at = Replies::at(depth("3"), true, Some(both), Place::Channel);
        assert_eq!(
            at,
            Replies::On {
                depth: depth("3"),
                lesser: vec![Needed::EmbedLinks, Needed::ReadMessageHistory],
            }
        );
        assert_eq!(at.unanswered(), None);
        // With a permission that does block missing too, all are named.
        let more = Permissions::from_bits(both.0 & !Needed::ViewChannels.bit());
        assert_eq!(
            Replies::at(depth("3"), true, Some(more), Place::Channel)
                .unanswered()
                .map(|l| l.iter().copied().collect::<Vec<_>>()),
            Some(vec![
                Needed::ViewChannels,
                Needed::EmbedLinks,
                Needed::ReadMessageHistory
            ])
        );
        for n in Needed::ALL {
            assert_eq!(
                n.blocks(),
                !matches!(n, Needed::EmbedLinks | Needed::ReadMessageHistory)
            );
        }
    }
}
