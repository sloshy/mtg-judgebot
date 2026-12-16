// Rating an answer from the web (#27, docs/DECISIONS.md D38, D50), and how
// one was rated. The two buttons sit under an answer in the chat, on the
// feed and on a call's page. Correct is recorded on the click, and a
// comment can be added to it after; Incorrect opens a form under the
// buttons (a comment, and a name to sign it with, both optional). The
// server says when the tab already rated the answer, and the page asks
// before replacing it. The tab's rater id is its session id (the one its
// questions share history under).
//
// Counts are Discord's: the web's are anonymous and never shape later
// answers, so they are shown only when the reader asks for them, a choice
// this browser remembers.

import { createSignal, For, Match, onSettled, Show, Switch } from "solid-js";
import {
  type FeedEntry,
  type PublicComment,
  type RateReply,
  type RateRequest,
  type RatingCounts,
  rateCall,
  type Score,
} from "./api";
import type { Locale, Messages } from "./messages";

/** Where ratings go from this page: the tab's rater id, its language, and
 * whether comments are shown publicly. Null until GET /api/about says
 * ratings are served here. */
const [rater, setRater] = createSignal<{
  session: string;
  locale: Locale | undefined;
  publicComments: boolean;
} | null>(null);

/** Let the page rate, as `session`, replying in `locale`; `publicComments`
 * when the operator shows comments on the public pages. */
export function enableRating(
  session: string,
  locale: Locale | undefined,
  publicComments: boolean,
): void {
  setRater({ session, locale, publicComments });
}

const WEB_KEY = "judgebot-web-ratings";

function storedShowWeb(): boolean {
  try {
    return localStorage.getItem(WEB_KEY) === "shown";
  } catch {
    return false;
  }
}

const [showWeb, setShowWeb] = createSignal(storedShowWeb());

/** Whether the reader includes the web's ratings: remembered in this
 * browser, shared by every page that shows ratings. */
export const webRatingsShown = showWeb;

/** Include the web's ratings, or hide them again. */
export function toggleWeb(): void {
  const next = !showWeb();
  setShowWeb(next);
  try {
    localStorage.setItem(WEB_KEY, next ? "shown" : "hidden");
  } catch {
    // Remembered for this page only.
  }
}

const SCORES: readonly Score[] = ["correct", "incorrect"];

type Step =
  | { step: "idle" }
  | { step: "form"; score: Score }
  | { step: "sending" }
  | { step: "confirm"; message: string; request: RateRequest; kept: string }
  // `comment`: a Correct is on record with nothing said, so one can be added.
  | { step: "done"; message: string; tone: "ok" | "caution"; comment: boolean };

/** The two buttons for call `call`, and what follows a click.
 * `onRated` hears a stored rating and the one it replaced. */
export function RateAnswer(props: {
  m: Messages;
  call: string;
  onRated?: (score: Score, replaced: Score | null) => void;
}) {
  const [step, setStep] = createSignal<Step>({ step: "idle" });
  const id = () => `rate-${props.call}`;
  let replaceButton: HTMLButtonElement | undefined;
  /** The buttons, to give focus back to the one that opened the form. */
  const buttons: Partial<Record<Score, HTMLButtonElement>> = {};
  const refocus = (score: Score) => queueMicrotask(() => buttons[score]?.focus());

  async function send(request: RateRequest) {
    const r = rater();
    if (r === null) return;
    setStep({ step: "sending" });
    const reply = await rateCall(props.call, request, r.session, r.locale, props.m);
    show(reply, request);
    // Back to the button the form came from, unless a question took focus.
    if (reply.kind !== "confirm") refocus(request.score);
  }

  function show(reply: RateReply, request: RateRequest) {
    // A Correct with nothing said yet: offer the comment form for it.
    const bare = request.score === "correct" && request.comment === undefined;
    switch (reply.kind) {
      case "rated":
        props.onRated?.(reply.score, reply.replaced);
        setStep({ step: "done", message: reply.message, tone: "ok", comment: bare });
        return;
      case "already_rated":
        setStep({ step: "done", message: reply.message, tone: "ok", comment: bare });
        return;
      case "confirm": {
        const earlier = reply.earlier;
        setStep({
          step: "confirm",
          message: reply.message,
          request,
          kept: props.m.rateKept(props.m.scoreName[earlier.score], earlier.commented),
        });
        queueMicrotask(() => replaceButton?.focus());
        return;
      }
      default:
        setStep({ step: "done", message: reply.message, tone: "caution", comment: false });
    }
  }

  function click(score: Score) {
    if (score === "correct") void send({ score });
    else setStep({ step: "form", score });
  }

  const formFor = (score: Score) => {
    const s = step();
    return s.step === "form" && s.score === score;
  };

  return (
    <Show when={rater()}>
      <div class="rate">
        <fieldset class="rate-buttons">
          <legend class="rate-ask">{props.m.rateAsk}</legend>
          <For each={SCORES}>
            {(score) => (
              <button
                type="button"
                ref={(el) => {
                  buttons[score] = el;
                }}
                class={["chip", `rate-${score}`]}
                aria-pressed={score === "correct" ? undefined : formFor(score) ? "true" : "false"}
                aria-expanded={score === "correct" ? undefined : formFor(score) ? "true" : "false"}
                aria-controls={score === "correct" ? undefined : `${id()}-form`}
                disabled={step().step === "sending"}
                onClick={() => click(score)}
              >
                {props.m.scoreName[score]}
              </button>
            )}
          </For>
        </fieldset>
        <Switch>
          <Match
            when={(() => {
              const s = step();
              return s.step === "form" ? s : false;
            })()}
          >
            {(s) => (
              <CommentForm
                m={props.m}
                id={`${id()}-form`}
                score={s().score}
                publicComments={rater()?.publicComments === true}
                onCancel={() => {
                  const score = s().score;
                  setStep({ step: "idle" });
                  refocus(score);
                }}
                onSend={(request) => void send(request)}
              />
            )}
          </Match>
          <Match when={step().step === "sending"}>
            <p class="rate-status" role="status">
              {props.m.rateSending}
            </p>
          </Match>
          <Match
            when={(() => {
              const s = step();
              return s.step === "confirm" ? s : false;
            })()}
          >
            {(s) => (
              <div class="rate-confirm">
                <p role="status">{s().message}</p>
                <p class="rate-actions">
                  <button
                    ref={replaceButton}
                    type="button"
                    class="chip chip-action"
                    onClick={() => void send({ ...s().request, replace: true })}
                  >
                    {props.m.rateReplace}
                  </button>
                  <button
                    type="button"
                    class="chip"
                    onClick={() => {
                      // This button goes with the question: back to the one asked with.
                      const score = s().request.score;
                      setStep({ step: "done", message: s().kept, tone: "ok", comment: false });
                      refocus(score);
                    }}
                  >
                    {props.m.rateKeep}
                  </button>
                </p>
              </div>
            )}
          </Match>
          <Match
            when={(() => {
              const s = step();
              return s.step === "done" ? s : false;
            })()}
          >
            {(s) => (
              <>
                <p class={["rate-status", `rate-status-${s().tone}`]} role="status">
                  {s().message}
                </p>
                <Show when={s().comment}>
                  <p class="rate-actions">
                    <button
                      type="button"
                      class="chip"
                      aria-controls={`${id()}-form`}
                      onClick={() => setStep({ step: "form", score: "correct" })}
                    >
                      {props.m.rateAddComment}
                    </button>
                  </p>
                </Show>
              </>
            )}
          </Match>
        </Switch>
      </div>
    </Show>
  );
}

/** The comment for a rating, and a name to sign it with. For an Incorrect
 * both are optional, and the form is how it is sent. For a Correct, which
 * is on record already, the comment is the point: it is required, and the
 * server adds it to that Correct. Focus moves to the comment. */
function CommentForm(props: {
  m: Messages;
  id: string;
  score: Score;
  publicComments: boolean;
  onCancel: () => void;
  onSend: (request: RateRequest) => void;
}) {
  let comment: HTMLTextAreaElement | undefined;
  let name: HTMLInputElement | undefined;
  onSettled(() => comment?.focus());
  const value = (el: HTMLInputElement | HTMLTextAreaElement | undefined) => {
    const v = el?.value.trim() ?? "";
    return v === "" ? undefined : v;
  };
  const adding = () => props.score === "correct";
  return (
    <form
      id={props.id}
      class="rate-form"
      aria-label={props.m.rateFormTitle(props.score)}
      onSubmit={(e) => {
        e.preventDefault();
        const said = value(comment);
        if (adding() && said === undefined) {
          // Only spaces: the field's `required` let it through.
          comment?.focus();
          return;
        }
        props.onSend({
          score: props.score,
          comment: said,
          // A name signs a comment; without one there is nothing to sign.
          name: said === undefined ? undefined : value(name),
          // Never `replace`: the server adds a comment to a Correct that
          // has none, and asks before anything else, which is the page's
          // Replace / Keep step. The rating may have changed in another tab.
        });
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") props.onCancel();
      }}
    >
      <p class="rate-form-title">{props.m.rateFormTitle(props.score)}</p>
      <label class="rate-field">
        <span>
          {props.m.rateComment(props.score)}{" "}
          <Show when={!adding()}>
            <span class="rate-optional">{props.m.rateOptional}</span>
          </Show>
        </span>
        <textarea ref={comment} name="comment" rows={4} maxlength={2000} required={adding()} />
      </label>
      <label class="rate-field">
        <span>
          {props.m.rateName} <span class="rate-optional">{props.m.rateOptional}</span>
        </span>
        <input ref={name} name="name" maxlength={100} autocomplete="nickname" />
      </label>
      <p class="rate-note">
        {props.publicComments ? props.m.rateFormNotePublic : props.m.rateFormNote}
      </p>
      <p class="rate-actions">
        <button type="submit" class="chip chip-action">
          {props.m.rateSend}
        </button>
        <button type="button" class="chip" onClick={() => props.onCancel()}>
          {props.m.rateCancel}
        </button>
      </p>
    </form>
  );
}

function add(a: RatingCounts, b: RatingCounts): RatingCounts {
  return {
    correct: a.correct + b.correct,
    incorrect: a.incorrect + b.incorrect,
  };
}

function total(c: RatingCounts): number {
  return c.correct + c.incorrect;
}

/** `ratings` with a web rating of `score` added and `replaced` taken away. */
export function withWebRating(
  ratings: FeedEntry["ratings"],
  score: Score,
  replaced: Score | null,
): FeedEntry["ratings"] {
  const web = { ...ratings.web };
  web[score] += 1;
  if (replaced !== null) web[replaced] = Math.max(0, web[replaced] - 1);
  return { ...ratings, web };
}

/** How a call was rated: Discord's counts, the web's too when the reader
 * includes them, and the button that includes or hides them. */
export function RatingsLine(props: { m: Messages; ratings: FeedEntry["ratings"] }) {
  const web = () => total(props.ratings.web);
  const shown = () =>
    showWeb() ? add(props.ratings.discord, props.ratings.web) : props.ratings.discord;
  return (
    <>
      {props.m.ratingsLine(shown(), props.ratings.judge)}
      <Show when={web() > 0}>
        {" "}
        <button
          type="button"
          class="link-button"
          aria-pressed={showWeb() ? "true" : "false"}
          onClick={toggleWeb}
        >
          {showWeb() ? props.m.hideWebRatings : props.m.includeWebRatings(web())}
        </button>
      </Show>
    </>
  );
}

/** Raters' comments, when the operator shows them: the rating each came
 * with, what it is filed under once it is tagged, and the rater's words,
 * never who they are. The web's follow the counts' choice. */
export function Comments(props: { m: Messages; comments: PublicComment[] }) {
  const shown = () => props.comments.filter((c) => c.rater_kind === "discord" || showWeb());
  return (
    <Show when={shown().length > 0}>
      <section class="comments" aria-label={props.m.commentsTitle}>
        <p class="comments-title">{props.m.commentsTitle}</p>
        <ul>
          <For each={shown()}>
            {(c) => (
              <li class="comment">
                <p class="comment-head">
                  {props.m.scoreName[c.score]}
                  <For each={c.tags}>
                    {(tag) => (
                      <>
                        {" "}
                        <span class="badge">{props.m.tagName[tag]}</span>
                      </>
                    )}
                  </For>
                </p>
                <p>{c.comment}</p>
              </li>
            )}
          </For>
        </ul>
      </section>
    </Show>
  );
}
