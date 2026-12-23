---
title: Discord commands and ratings
description: The seven slash commands, how to phrase a question, what the buttons do, and what a rating changes.
sidebar:
  order: 1
---

The commands work in the one server the operator registered them in, or in every server
the bot is in when they are registered globally. Registered globally, `/card`, `/rule`,
`/help`, `/license` and `/forget` also work in a DM with the bot. `/judge` and
`/judge-private` work only in a server.

## `/judge question:`

Ask in plain language. Nicknames work ("bob", "goyf", "snappy", "t3feri"). The alias list
is `data/aliases.yaml` in the repository, and pull requests adding to it are welcome. Use
brackets like `[[Full Card Name]]` to avoid ambiguity. A bracketed name matches only the
card with that exact name (current or printed, including one face of a split or
double-faced card), or the one card a listed nickname stands for (`[[bob]]`). Anything
else in brackets, such as a near miss, is offered back as a choice rather than corrected.
Answers take twenty to forty-five seconds. The bot acknowledges at once and edits the
reply in.

![A Discord reply to /judge asking when a player first gets priority. The answer runs to two paragraphs with rule numbers inline, six rule quotations follow in an embed with the confidence and CR version, and three rating buttons sit beneath.](../../../assets/screenshots/discord-answer-rules.png)

The reply opens with a non-pinging `@you asked:` header, then the ruling, then a citation
per line. Rule citations link to the rule on the Yawgatog mirror of the Comprehensive
Rules. Rulings, Oracle text and format legality link to the card on Scryfall. The footer names the cards
the question was resolved to, so you can check that "bob" was taken to mean Dark
Confidant. It also gives the model's confidence and the CR version it answered from.

### Unreleased cards

Scryfall lists previewed cards weeks before their set comes out, and the judge answers
questions about them. Until the set's Comprehensive Rules update is published (usually a
week before release), the rules may not have the card's new keywords or creature types.
An answer about such a card opens with a note naming it:

> **Note:** This question references unreleased cards. The Comprehensive Rules might not
> have enough information to properly evaluate one or more of them (Seven of Nine).

During prerelease week, once the set's update is loaded and mentions every type and
keyword on the card, the note is not shown. An answer about a card that was not out yet is
never shown to the model as an example, even after the card's release.

If a name could mean several cards ("Tibalt", "Emrakul") you get a **did you mean…?** row
of up to five buttons. Only the person who asked can pick, once, within ten minutes. A
pick still works after the bot restarts, because the message holds the question. That is
also why a question is at most 1300 characters. If a name matches nothing, the reply says
which and suggests `[[Full Card Name]]`. Tournament-policy and price questions are
declined after the cheap classification step, before the expensive synthesis call.

![A Discord reply asking which Tibalt was meant: a numbered list of three cards, and a button for each.](../../../assets/screenshots/discord-did-you-mean.png)

Ask a follow-up in the same channel and the bot sees the recent question-and-answer pairs
from that channel as history, so "what if it had flash?" works.

Each member can ask a limited number of questions per window (six per ten minutes unless
the operator changed `JUDGE_USER_LIMIT`). Past it, the bot tells the asker alone how long
is left. A question turned away as "busy" or over the limit does not count. Any other
question does, answered or not. Picking a card from a "did you mean…?" row does not count again, and
`/card` and `/rule` are never limited.

### `/judge-private question:`

`/judge-private` asks the same way as `/judge` and shows the answer to you alone, as
Discord's "Only you can see this" message. A private answer stands by itself:

- It reads no channel history, so it cannot be a follow-up, and no later question in
  the channel reads it.
- It is stored like any other call, with your user id and username, marked private.
  Only the operator can see it. It is never shown publicly and never becomes an example
  for a later question. It is still sent to the model provider and leaves the same log
  lines as any question.
- It has rating buttons, which only you see.
- "Did you mean…?" still works, privately.

Discord fixes who sees a reply when the bot acknowledges the command, so a private answer
cannot be made public afterwards. Ask again with `/judge`.

## `/card name:` and `/rule id:`

Lookups from the bot's database. They call no model, cost nothing and answer at once.

- `/card` takes a name or nickname, resolved as `/judge` resolves it, and shows every
  face's mana cost, color indicator, type line, current Oracle text and printed power
  and toughness, loyalty or defense, then the card's color identity and its rulings,
  newest first. The title links to the card on Scryfall. A name that could mean several cards
  lists them.
- `/rule` takes a rule number: `702.19` (the rule with its sub-rules and examples),
  `702.19b` (one sub-rule) or `702` (the section, as many whole rules as fit). The title
  links to the rule on the Yawgatog mirror, and the footer is the CR version. A rule
  longer than an embed is cut, with a note to ask for one sub-rule.

Both post in the channel.

![The /card reply for Dark Confidant: the name as a link, the mana cost drawn as symbols, the type line, the Oracle text, and two rulings, each with its date.](../../../assets/screenshots/discord-card-lookup.png)

## Rating buttons

Every answer has two rating buttons, **Incorrect** and **Correct** (and a
[Reply](#replies) button after them where replies are on). A
rating's score changes only which past answers are shown to the model as examples when
a similar question comes in. Scores are smoothed (a Bayesian mean with a
prior halfway between the two and a weight of three votes), so one early vote cannot
swing an answer's standing. Answers rated below 1.5 with at least five votes are
excluded, and so is one a judge rated *Incorrect* (see below) or one about a card that was
not out yet when it was answered. *Incorrect* counts 1 and *Correct* 3.

- **Correct** is recorded at once. Its confirmation, which only you see, has an **Add a
  comment** button for something the answer should also have said.
- **Incorrect** opens a short form, which only you see, with one optional text of up to
  2000 characters: what the answer got wrong and what it should have said. Submitting
  the form records the rating, with or without a comment. Closing it records nothing.
- A comment goes to the operator's feedback queue, beside the question, the answer,
  its citations and cards, so they can fix what went wrong (a card note, a nickname, a
  prompt). The model that answers questions never reads it. Unless the operator turned
  it off, a separate small model reads each comment and files it under tags
  (a correction, additional context, a citation that does not support the answer,
  spam and so on) so the operator can sort the queue. A tag never changes your rating.
- When the operator sets `JUDGE_PUBLIC_FEEDBACK=true`, a comment can also be shown on
  the answer's public web page, without your name; the form's hint and the confirmation
  say so. It appears once it has been tagged. A comment tagged spam, harassment or junk
  is never shown, and one the operator dismisses is taken off the page.
- Rating an answer you already rated asks first: "You already rated this answer
  **Correct**, with a comment. Replace both with **Incorrect**?" **Replace** goes on
  to the *Incorrect* form, or records *Correct*; **Keep** changes nothing and says what
  is on record. Pressing **Incorrect** again on an answer you rated *Incorrect* asks
  the same way before the form opens.
- Pressing **Correct** again on an answer you rated *Correct* says it is already
  recorded, with **Add a comment** or, when it has one, **Edit your comment**. The form
  opens on the comment you wrote. Saving it changes the comment alone, and saving it
  empty removes the comment and keeps the rating.
- An answer posted before the bot was upgraded to 3.0 still shows a **Partially
  correct** button. It rates the answer *Incorrect*.

After an **Incorrect** rating, the confirmation names the operator, who reads every
comment given. When the instance's source is on GitHub, it also links that repository's
*Wrong or unhelpful ruling* issue form, for a wrong answer the project should hear about.

Members holding the server's judge role (`JUDGE_ROLE`, default `Judge`) rate with an
override. The most recent judge rating replaces the crowd's score for that answer, so a
judge's Incorrect excludes it at once, however few votes it has. The
rules always outrank examples. Prior answers are rendered after the CR material and labeled
with their rating, and the model is told they are precedent, not authority.

A past answer is retired automatically when its citations stop holding against the
current rules, rulings, Oracle text or format legality (a new CR release, an erratum, a
banned-list change). It comes back if
the text is restored.

## Mentions

Mention the bot in a message with your question, and the bot answers under the message.
An operator can turn this off (`DISCORD_MENTIONS=false`): the bot then answers no
message, and a reply goes through the [Reply button](#replies). Where it is on, `/help`
has a **Mention** paragraph.

- **It is a `/judge` question.** The same answer, citations and rating buttons, the same
  allowance, and the channel's earlier questions as context. It is stored with your
  username and may be listed on the public feed, like one.
- **Mention the bot, not its role.** Discord offers both under the same name. A mention
  of the role does not reach the bot.
- **Always public.** Everyone in the channel sees the question and the answer. Use
  `/judge-private` to ask privately.
- **Write the question in the same message** as the mention. A mention alone gets a note
  saying so.
- **Card names** work as in `/judge`: `[[Full Card Name]]` when a nickname or a short
  name is not understood, and "did you mean…?" buttons when a name could be several
  cards.
- **Only your message is read.** A mention in a reply to someone else's message asks
  what your message says, not what theirs does.
- **Not in every channel.** The bot needs permissions of its own in a channel to answer
  a message there. Where it lacks one, it says so in the channel and names what a server
  admin has to grant. You get that note three times a minute at most. In a channel the
  bot cannot see or send in, a mention gets no answer at all.

## Replies

Where the operator has turned replies on (`JUDGE_REPLY_DEPTH`), an answer has a
**Reply** button after its rating buttons. There are two ways to reply:

- **The Reply button.** Press it, write your reply in the form and send it. The bot
  posts its answer in the channel with your reply restated above it. This works
  wherever an answer is, for anyone who may send messages in that channel.
- **A Discord reply.** Reply to the bot's answer the way you reply to any message, and
  the bot answers under your reply. This works only where the bot answers messages
  ([Mentions](#mentions)): `/help` says "You can also reply to my message" where it
  does.

Either way:

- **Anyone can reply**, to their own question or to someone else's.
- **Write the reply in words.** An image or a sticker alone has nothing to answer.
- **The reply is read with its conversation**: the question, the answer and every reply
  between them, with the rules and card text they cited. Other questions in the channel
  are not part of it.
- **The rules decide.** A reply that says the answer is wrong is checked against the
  rules, not agreed with. If the answer holds, the bot says so and why. If it was wrong,
  the bot says that, gives the ruling the rules support, and asks you to rate the
  original answer as incorrect.
- **Citations are not repeated.** A reply's citations are the ones it adds. What the
  earlier answers cited is still above it.
- **No rating buttons.** A reply is not rated. To report a wrong answer, rate the
  original. A reply's answer has the Reply button alone, while the conversation may
  go on.
- **A conversation has a length limit**, set by the operator. Its last answer has no
  Reply button, and `/judge` starts a new question.
- **It is stored like a question.** A reply is kept with your username and may be listed
  on the public feed, like a `/judge` question.
- **It counts as a question** against your `/judge` allowance, and waits for a free slot
  like one.

A reply through the button that is not answered (no text, too long, the conversation
full, busy, your allowance used up) gets a note only you see. Where the bot was busy or
your allowance was used up, the note gives your reply back so you can send it again.

For a Discord reply:

- **Leave the mention on.** Discord shows the bot a reply's text only when the reply
  mentions it, which it does unless you switch **@ON** off. A reply sent without it gets
  a note saying so, unless the operator has enabled Message Content. Replying to that
  note with the mention on, or pressing **Reply** under the answer, asks the reply.
- **Not in every channel.** The bot needs permissions of its own in a channel to answer
  a message there. Where it lacks one, its answer ends with "To reply here, use the
  Reply button: I can't answer a message in this channel. /help says why.", and `/help`
  used there lists what a server admin has to grant. A Discord reply sent there anyway
  is told the same, if the bot can send in the channel.
- **Notes are limited.** The bot's notes about Discord replies it did not answer are
  ordinary messages in the channel. You get three a minute, and nothing past that.

A card name the bot cannot place is listed with its candidates, without buttons: reply
again with the card written as `[[Full Card Name]]`.

`/judge-private` answers cannot be replied to and have no Reply button. Only you see
them.

## `/help`

Two replies, both ephemeral, so only you see them. A long one is split: the source
notice where it is too long to share a message, and what is said of messages and replies
in a channel where the bot lacks every permission.

- what the bot does and how to ask, with asking by mention and replying where the
  operator has them on
- a **Data.** list (the Comprehensive Rules release loaded, when the data was last
  refreshed, and whether the latest refresh failed), what it stores, that a question not
  asked private may be listed on the web app's public feed (unless the operator set
  `JUDGE_FEED=false`), then the same notice as `/license`: where the source is and who
  runs this instance.

## `/license`

The source offer, shown only to you:

- the repository holding this instance's source code
- the commit it was built from, linked into the repository
- the licence (AGPL-3.0-or-later) and the copyright
- the Discord username of whoever runs this instance, and their support address if they
  set one.

An unmodified build names the upstream repository. An operator running a modified version
points it at their fork with `JUDGE_SOURCE_URL`. The username is `JUDGE_OPERATOR_DISCORD`,
which the bot does not start without.

## During an upgrade

While the instance migrates its database for a major release, usually a minute or two,
`/judge` answers with your question and a **Retry** button instead of an answer. Press
it once the upgrade is done to ask the same question again; only you can press it, and
it counts as one question. `/card`, `/rule`, `/forget` and the rating and "did you
mean?" buttons say the bot is being upgraded and change nothing. `/help` and `/license`
work as usual.

## `/forget`

Deletes every rating you have recorded, removes your user id and username from every
question you asked, and anonymizes every failed call of yours. It tells you how many of
each there were.
- A question you asked in the channel keeps its text, which the channel saw, and is shown
  as asked anonymously, on the web app's feed too.
- A private question keeps its time and thread. Its question and answer are replaced,
  and what it cited and which cards it was about are removed.
- A failed call keeps its time, thread and whether it was private. Its question, error and
  the model's text are replaced.
