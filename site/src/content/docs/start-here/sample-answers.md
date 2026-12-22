---
title: Sample answers
description: What the judge's answers look like, as screenshots of the web app and five answers copied verbatim from a published evaluation run.
sidebar:
  order: 3
---

The following are sample answers given by the bot so you can see how it works without running it yourself.

![The web app answering a question about Dark Confidant and Tarmogoyf: the ruling, six linked citations, the cards the question was resolved to, and the confidence.](../../../assets/screenshots/web-answer-light.png)

A nickname that could mean several cards gets a question back:

![The web app asking which Tibalt was meant, with three cards to choose from.](../../../assets/screenshots/web-did-you-mean.png)

On Discord the answer arrives as a message, with the citations in an embed and the rating
buttons beneath it. The "did you mean…?" choices are buttons too.

![A Discord reply to /judge. It restates the question about revealing an X-cost spell to Dark Confidant and answers in two paragraphs that X counts as 0, with a rule number inline and mana symbols drawn as pictures. An embed quotes a dated Dark Confidant ruling, the card's Oracle text and rule 107.3g, and ends with "Cards: Dark Confidant", the confidence and the CR version. Three buttons follow: Incorrect, Partially correct, Correct.](../../../assets/screenshots/discord-answer-citations.png)

![A Discord reply asking which Tibalt was meant: a numbered list of three cards, and a button for each.](../../../assets/screenshots/discord-did-you-mean.png)

## Where these come from

The five answers below are copied from `eval/published/v3-default-r1.json`, the 2026-12-21
run of the [gold evaluation set](../../how-it-works/evaluation/) on the default
configuration (`claude-opus-5-6` at medium effort on both stages, Voyage embeddings). The
run file holds all 29.

Nothing is edited except the one note on the last sample. Each question is as the gold
set asks it, typos and all. The answer, citations, time and cost are as the run recorded
them.

Every quote was checked verbatim against its source before the answer was accepted, and
each is shown whole. Rule numbers link to the Yawgatog mirror, as they do in a real
answer.

## Layers: Humility and Opalescence

**Asked**

> ok classic one. I have [[Humility]] out and my opponent drops [[Opalescence]]. what are Humility and Opalescence now?? are all my creatures still 1/1? does the answer change if Opalescence was out first?

**Answered**

> **Humility** is a 4/4 enchantment creature with no abilities. **Opalescence** is just a noncreature enchantment that keeps its ability, since it only affects "Each other non-Aura enchantment". Your ordinary creatures are still 1/1 with no abilities.
>
> Walking the layers:
> - Layer 4 (`613.1d`): Opalescence makes Humility a creature that's still an enchantment.
> - Layer 6 (`613.1f`): Humility removes all abilities from all creatures, now including itself. Its effect has started to apply, so it keeps applying in later layers even though the ability is gone (`613.6`).
> - Layer 7b (`613.4b`): both effects set base power and toughness, so they apply in timestamp order (`613.7`). Humility is older, so it makes every creature 1/1 first. Then Opalescence makes Humility 4/4, its mana value. Opalescence doesn't touch your ordinary creatures, so they stay 1/1.
>
> Any other non-Aura enchantment also becomes a creature with no abilities, with power and toughness equal to its mana value.
>
> If Opalescence was out first, only the layer 7b order changes: Opalescence sets Humility to 4/4, then Humility's later effect sets it to 1/1. So Humility is a 1/1 with no abilities, and so are any other animated enchantments. Opalescence is still not a creature, and your ordinary creatures are 1/1 with no abilities either way.
>
> +1/+1 counters and pump effects still apply on top of these numbers, in layer 7c (`613.4c`).

- [**613.6**](https://yawgatog.com/resources/magic-rules/#R6136) “If an effect starts to apply in one layer and/or sublayer, it will continue to be applied to the same set of objects in each other applicable layer and/or sublayer”
- [**613.7**](https://yawgatog.com/resources/magic-rules/#R6137) “An effect with an earlier timestamp is applied before an effect with a later timestamp.”
- [**613.4b**](https://yawgatog.com/resources/magic-rules/#R6134b) “Effects that set power and/or toughness to a specific number or value are applied.”
- [**613.4c**](https://yawgatog.com/resources/magic-rules/#R6134c) “Effects and counters that modify power and/or toughness”
- [**613.1d**](https://yawgatog.com/resources/magic-rules/#R6131d) “Layer 4: Type-changing effects are applied.”
- [**613.1f**](https://yawgatog.com/resources/magic-rules/#R6131f) “Layer 6: Ability-adding effects, keyword counters, ability-removing effects”
- **Oracle text — Opalescence** “Each other non-Aura enchantment is a creature in addition to its other types”
- **Ruling — Humility** “The rest of it will apply even if the permanent loses its ability before it's finished applying.”

Confidence: High · CR 2026-11-06 · 10 s · 2 model calls · $0.09

## Trample and deathtouch, and a misremembered card

**Asked**

> I attack with a 5/5 trample that also has deathtouch (Questing Beast) and they block with a 4/4. how much can I trample over? my opponent says I have to assign 4 to the blocker first

**Answered**

> If it really has trample, you can trample over 4: assign 1 damage to the 4/4 blocker and the other 4 to the player or planeswalker you're attacking. Your opponent is wrong that you must assign 4 to the blocker first.
>
> Trample only requires you to assign lethal damage to the blocker before assigning the excess elsewhere (`702.19b`). With deathtouch, any nonzero amount of combat damage counts as lethal damage (`702.2c`), so 1 is enough. That 1 damage will also normally destroy the 4/4 (`702.2b`).
>
> One thing to check: **Questing Beast** doesn't have trample itself. Its keywords are "Vigilance, deathtouch, haste", so something else has to be giving it trample. Without trample, all 5 damage goes to the single blocker and none goes through (`510.1c`).

- [**702.19b**](https://yawgatog.com/resources/magic-rules/#R70219b) “Once all those blocking creatures are assigned lethal damage, any excess damage is assigned as its controller chooses among those blocking creatures and the player, planeswalker, or battle”
- [**702.2c**](https://yawgatog.com/resources/magic-rules/#R7022c) “Any nonzero amount of combat damage assigned to a creature by a source with deathtouch is considered to be lethal damage”
- [**702.2b**](https://yawgatog.com/resources/magic-rules/#R7022b) “A creature with toughness greater than 0 that’s been dealt damage by a source with deathtouch since the last time state-based actions were checked is destroyed as a state-based action.”
- [**510.1c**](https://yawgatog.com/resources/magic-rules/#R5101c) “If exactly one creature is blocking it, it assigns all its combat damage to that creature.”
- **Oracle text — Questing Beast** “Vigilance, deathtouch, haste”

Confidence: High · CR 2026-11-06 · 9 s · 2 model calls · $0.08

## An old printing against the current Oracle text

**Asked**

> old school question. my Waylay (Urza's Saga printing) says 'at end of turn, remove them from the game'. so I cast it during my opponent's end step, the knights survive since the end step already started, and I get to swing with them on my turn right? classic waylay trick

**Answered**

> No, that trick no longer works. **Waylay**'s current Oracle text, which overrides your printed wording, is: "Create three 2/2 white Knight creature tokens. Exile them at the beginning of the next cleanup step."
>
> If you cast it during your opponent's end step, the next cleanup step is the one right after it, in that same turn. The delayed trigger goes off there and is put on the stack, players get priority, and the Knights are exiled when it resolves, before your turn begins (`514.3a`).
>
> Your reasoning does hold for cards that say "at the beginning of the next end step": if that trigger is created during the end step, it waits until the next turn's end step (`513.2`). Waylay looks for the cleanup step instead, so it doesn't get that delay.
>
> The Knights can still be useful as surprise blockers if you cast Waylay during your opponent's turn before blocks.

- **Oracle text — Waylay** “Create three 2/2 white Knight creature tokens. Exile them at the beginning of the next cleanup step.”
- [**514.3a**](https://yawgatog.com/resources/magic-rules/#R5143a) “any triggered abilities are waiting to be put onto the stack (including those that trigger “at the beginning of the next cleanup step”)”
- [**513.2**](https://yawgatog.com/resources/magic-rules/#R5132) “if a delayed triggered ability that triggers “at the beginning of the next end step” is created during this step, that ability won’t trigger until the next turn’s end step”

Confidence: High · CR 2026-11-06 · 7 s · 2 model calls · $0.05

## Commander: colour identity and the command zone

**Asked**

> commander q: my commander is [[Kenrith, the Returned King]]. two things: 1) can I run Nicol Bolas, the Ravager since Kenrith's text mentions all 5 colors? and 2) someone bounced Kenrith to my hand with Unsummon - does he go to the command zone or is that only for graveyard/exile?

**Answered**

> **1) Yes.** Color identity counts mana symbols in the card's rules text as well as its mana cost (`903.4`). **Kenrith, the Returned King** costs {4}{W} and has {R}, {G}, {W}, {U} and {B} in his ability costs, so his color identity is all five colors. **Nicol Bolas, the Ravager** is blue, black and red (his back face counts too, per `903.4d`, and adds nothing new), so he fits under `903.5c`. It's the mana symbols that matter, not the text mentioning colors in words.
>
> **2) Your choice: command zone or hand.** It isn't only for graveyard and exile. When **Unsummon** would return Kenrith to your hand, you may put him into the command zone instead (`903.9b`). This is a replacement effect, so you decide as he would leave the battlefield, and if you choose the command zone he never touches your hand.
>
> Graveyard and exile work slightly differently: he actually goes there first, then you may move him to the command zone as a state-based action (`903.9a`).
>
> Keeping him in hand can be useful: the extra {2} for each previous cast applies only when he's cast from the command zone (`903.8`), so casting him from your hand avoids the tax.

- [**903.4**](https://yawgatog.com/resources/magic-rules/#R9034) “The color identity of a card is the color or colors of any mana symbols in that card’s mana cost or rules text”
- [**903.4d**](https://yawgatog.com/resources/magic-rules/#R9034d) “The back face of a double-faced card (see rule 712) is included when determining a card’s color identity.”
- [**903.5c**](https://yawgatog.com/resources/magic-rules/#R9035c) “A card can be included in a Commander deck only if every color in its color identity is also found in the color identity of the deck’s commander.”
- [**903.9b**](https://yawgatog.com/resources/magic-rules/#R9039b) “If a commander would be put into its owner’s hand or library from anywhere, its owner may put it into the command zone instead.”
- [**903.9a**](https://yawgatog.com/resources/magic-rules/#R9039a) “its owner may put it into the command zone. This is a state-based action.”
- [**903.8**](https://yawgatog.com/resources/magic-rules/#R9038) “A commander cast from the command zone costs an additional {2} for each previous time the player casting it has cast it from the command zone that game.”

Confidence: High · CR 2026-11-06 · 8 s · 2 model calls · $0.08

## Out of scope: a price question

**Asked**

> how much is a snappy going for these days? thinking about picking up a playset

**Answered**

> I only answer Magic rules questions. For tournament policy (MTR/IPG), see the Magic Tournament Rules or ask a tournament judge.

(The run file records this outcome as `OutOfScope`. The sentence above is what Discord
and the web app show for it.)

Declined after the classification call, before synthesis · 1 s · 1 model call · $0.003
