// /admin/feedback: the feedback queue (#27, docs/DECISIONS.md D38, D50).
// Every rating given a comment, newest first, with the filters the queue
// takes; what is tagged spam, harassment or junk is listed only when asked
// for. /admin/feedback/<id>: one item, its comment beside the call's full
// material, the form that files it under tags and the form that closes it.

import {
  action,
  createMemo,
  createOptimistic,
  createSignal,
  For,
  Show,
  useContext,
} from "solid-js";
import { call } from "../action";
import type { Interface } from "../api";
import { Message, PersonAvatar } from "../Chat";
import { createDraft } from "../draft";
import { LoadBoundary, LoadFailure } from "../LoadBoundary";
import { createPages } from "../pages";
import {
  type AdminQueueFilter,
  FEEDBACK_TAGS,
  type FeedbackTag,
  href,
  QUEUE_STATUSES,
  RATER_KINDS,
  RouterContext,
} from "../router";
import { type AdminContext, adminWords } from "./Admin";
import {
  type Credentials,
  closeItem,
  fetchItem,
  fetchQueue,
  type ItemView,
  type QueueItem,
  tagItem,
} from "./api";
import { CallDetailView } from "./Call";
import type { AdminMessages } from "./messages";

const INTERFACES: readonly Interface[] = ["discord", "web", "mcp", "cli", "agent_session", "agent"];

export function FeedbackPage(props: { ctx: AdminContext; filter: AdminQueueFilter }) {
  const router = useContext(RouterContext);
  const m = () => props.ctx.m;
  const pages = createPages(
    () => ({
      filter: { ...props.filter },
      by: props.ctx.by,
      visit: router.location().visit,
    }),
    ({ filter, by }, cursor) => fetchQueue(filter, cursor, by),
  );

  return (
    <section class="page">
      <header class="page-head">
        <div>
          <h2>{m().feedbackTitle}</h2>
          <p class="page-intro">{m().feedbackIntro}</p>
        </div>
      </header>
      <Filters ctx={props.ctx} filter={props.filter} />
      <LoadBoundary m={props.ctx.pub} words={adminWords(props.ctx)} on={router.location()}>
        <Show
          when={pages.items().length > 0}
          fallback={
            // A page whose every item the server left out (values it could
            // not read) is empty but has a next: not "nothing here".
            <Show when={!pages.hasMore()}>
              <p class="admin-empty">{m().feedbackEmpty}</p>
            </Show>
          }
        >
          <ul class="rows">
            <For each={pages.items()}>
              {(item) => (
                <li>
                  <Row ctx={props.ctx} item={item} />
                </li>
              )}
            </For>
          </ul>
        </Show>
        <Show when={pages.failure()}>
          {(error) => (
            <LoadFailure m={props.ctx.pub} words={adminWords(props.ctx)} error={error()} />
          )}
        </Show>
        <Show when={pages.hasMore()}>
          <p class="more">
            <button
              type="button"
              class="button-quiet"
              disabled={pages.loading()}
              onClick={() => pages.more()}
            >
              {pages.loading() ? m().loading : m().loadMoreFeedback}
            </button>
          </p>
        </Show>
      </LoadBoundary>
    </section>
  );
}

/** The filters, as a form whose submission is a new address. */
function Filters(props: { ctx: AdminContext; filter: AdminQueueFilter }) {
  const router = useContext(RouterContext);
  const m = () => props.ctx.m;
  let form: HTMLFormElement | undefined;
  const value = (name: string) => {
    const v = form?.elements.namedItem(name);
    return v instanceof HTMLSelectElement ? v.value : "";
  };
  const ticked = (name: string) => {
    const v = form?.elements.namedItem(name);
    return v instanceof HTMLInputElement && v.checked;
  };
  const [status, setStatus] = createDraft(() => props.filter.status ?? "");
  const [tag, setTag] = createDraft(() => props.filter.tag ?? "");
  const [where, setWhere] = createDraft(() => props.filter.interface ?? "");
  const [rater, setRater] = createDraft(() => props.filter.rater ?? "");
  const [unwanted, setUnwanted] = createDraft(() => (props.filter.unwanted === true ? "true" : ""));
  return (
    <form
      ref={form}
      class="admin-filters"
      onSubmit={(e) => {
        e.preventDefault();
        router.navigate(
          href({
            page: "admin",
            view: {
              view: "feedback",
              filter: {
                status: QUEUE_STATUSES.find((s) => s === value("status")),
                tag: FEEDBACK_TAGS.find((t) => t === value("tag")),
                unwanted: ticked("unwanted") ? true : undefined,
                interface: INTERFACES.find((i) => i === value("interface")),
                rater: RATER_KINDS.find((k) => k === value("rater")),
              },
            },
          }),
        );
      }}
    >
      <label class="admin-field">
        <span>{m().filterStatus}</span>
        <select name="status" value={status()} onChange={(e) => setStatus(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={QUEUE_STATUSES}>{(s) => <option value={s}>{m().statusName[s]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterTag}</span>
        <select name="tag" value={tag()} onChange={(e) => setTag(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={FEEDBACK_TAGS}>{(t) => <option value={t}>{m().tagName[t]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterInterface}</span>
        <select name="interface" value={where()} onChange={(e) => setWhere(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={INTERFACES}>{(i) => <option value={i}>{m().interfaceName[i]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterRater}</span>
        <select name="rater" value={rater()} onChange={(e) => setRater(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={RATER_KINDS}>{(k) => <option value={k}>{m().raterName[k]}</option>}</For>
        </select>
      </label>
      <label class="admin-check">
        <input
          type="checkbox"
          name="unwanted"
          checked={unwanted() === "true"}
          onChange={(e) => setUnwanted(e.currentTarget.checked ? "true" : "")}
        />
        {m().filterUnwanted}
      </label>
      <p class="admin-actions">
        <button type="submit" class="chip chip-action">
          {m().applyFilters}
        </button>
        <a
          onClick={() => {
            setStatus("");
            setTag("");
            setWhere("");
            setRater("");
            setUnwanted("");
          }}
          class="chip"
          href={href({ page: "admin", view: { view: "feedback", filter: {} } })}
        >
          {m().clearFilters}
        </a>
      </p>
    </form>
  );
}

/** One item as a line linking to its page: who, the question, then the
 * state, the comment's tags, the rating and when. */
function Row(props: { ctx: AdminContext; item: QueueItem }) {
  const m = () => props.ctx.m;
  const i = () => props.item;
  return (
    <a class="row admin-row" href={href({ page: "admin", view: { view: "item", id: i().id } })}>
      <span class="row-line">
        <PersonAvatar name={i().rater_name} />
        <span class="row-question">{i().question}</span>
        <span class="row-facts">
          <span class={["tag-status", `tag-status-${i().status}`]}>
            {m().statusName[i().status]}
          </span>
          <Tags ctx={props.ctx} item={i()} />
          <span>{m().scoreName[i().score]}</span>
          <span>{m().raterName[i().rater_kind]}</span>
          <span>{m().interfaceName[i().interface]}</span>
          <time datetime={i().opened_at}>{m().when(i().opened_at)}</time>
        </span>
      </span>
    </a>
  );
}

/** A comment's tags as badges, or that it has none: not yet, while the
 * tagging model has it; not from the model, which was given up on; or not
 * at all. */
function Tags(props: { ctx: AdminContext; item: QueueItem }) {
  const m = () => props.ctx.m;
  const none = () => {
    if (props.item.tag_wait === "failed") return m().tagFailed;
    return props.item.tag_wait === "pending" ? m().tagPending : m().noTags;
  };
  return (
    <Show when={props.item.tags.length > 0} fallback={<span class="badge">{none()}</span>}>
      <For each={props.item.tags}>{(tag) => <span class="badge">{m().tagName[tag]}</span>}</For>
    </Show>
  );
}

export function ItemPage(props: { ctx: AdminContext; id: string }) {
  const m = () => props.ctx.m;
  const router = useContext(RouterContext);
  const asked = () => ({ id: props.id, by: props.ctx.by, visit: router.location().visit });
  const read = createMemo(() => {
    const { id, by } = asked();
    return fetchItem(id, by);
  });
  return (
    <section class="page">
      <p class="back">
        <a href={href({ page: "admin", view: { view: "feedback", filter: { status: "open" } } })}>
          <span aria-hidden="true">←</span>
          {m().backToFeedback}
        </a>
      </p>
      <LoadBoundary
        m={props.ctx.pub}
        words={adminWords(props.ctx)}
        missing={m().itemMissingTitle}
        on={router.location()}
      >
        {/* Keyed on the id, not the value: the same item read again (a new
            token, another visit) keeps its forms and what they hold, while
            another item (a jump through history) starts with fresh ones. */}
        <Show when={read().item.id} keyed>
          {(_id) => <Item ctx={props.ctx} view={read()} />}
        </Show>
      </LoadBoundary>
    </section>
  );
}

/** The rater's comment as their message, the item's facts, the forms that
 * tag and close it, then the call whole. */
function Item(props: { ctx: AdminContext; view: ItemView }) {
  // The item as read, then as the server answered the last save with it.
  const [item, setItem] = createSignal(() => props.view.item);
  // Which form is being saved. Both are locked meanwhile: each answer brings
  // the whole item, so two saves at once could leave the older one on screen.
  const [saving, setSaving] = createOptimistic<Saving>(null);
  const m = () => props.ctx.m;
  const i = item;
  return (
    <>
      <article class="exchange">
        <Message
          class="msg-asker"
          avatar={<PersonAvatar name={i().rater_name} />}
          name={m().raterText(i().rater_kind, i().rater, i().rater_name)}
          header={
            <>
              <Tags ctx={props.ctx} item={i()} />
              <Show when={i().tagged_by}>
                {(by) => <span class="admin-note">{m().taggedBy[by()]}</span>}
              </Show>
              <Show when={i().judge}>
                <span class="tag-private">{m().judgeTag}</span>
              </Show>
              <time class="msg-time" datetime={i().rated_at}>
                {m().when(i().rated_at)}
              </time>
            </>
          }
        >
          <div class="bubble bubble-asker admin-comment">
            <p>
              <strong>{m().scoreName[i().score]}</strong>
            </p>
            <Show when={i().comment} fallback={<p class="admin-note">{m().commentNone}</p>}>
              {(text) => <p>{text()}</p>}
            </Show>
          </div>
        </Message>
      </article>

      <section class="admin-section" aria-labelledby="item-title">
        <h3 id="item-title">{m().itemTitle}</h3>
        <dl class="admin-facts">
          <dt>{m().factStatus}</dt>
          <dd>
            <span class={["tag-status", `tag-status-${i().status}`]}>
              {m().statusName[i().status]}
            </span>
          </dd>
          <dt>{m().factRating}</dt>
          <dd>{m().scoreName[i().score]}</dd>
          <dt>{m().factRater}</dt>
          <dd>{m().raterText(i().rater_kind, i().rater, i().rater_name)}</dd>
          <dt>{m().factOpened}</dt>
          <dd>
            <time datetime={i().opened_at}>{m().when(i().opened_at)}</time>
          </dd>
          <Show when={i().resolved_at}>
            {(at) => (
              <>
                <dt>{m().factClosed}</dt>
                <dd>
                  <time datetime={at()}>{m().when(at())}</time>
                </dd>
              </>
            )}
          </Show>
          <Show when={i().note}>
            {(note) => (
              <>
                <dt>{m().factNote}</dt>
                <dd>{note()}</dd>
              </>
            )}
          </Show>
          <Show when={i().fixed_by}>
            {(fix) => (
              <>
                <dt>{m().factFixedBy}</dt>
                <dd>{fix()}</dd>
              </>
            )}
          </Show>
          <Show when={i().ip}>
            {(ip) => (
              <>
                <dt>{m().factAddress}</dt>
                <dd>
                  <code>{ip()}</code>
                </dd>
              </>
            )}
          </Show>
          <Show when={i().user_agent}>
            {(ua) => (
              <>
                <dt>{m().factUserAgent}</dt>
                <dd>{ua()}</dd>
              </>
            )}
          </Show>
        </dl>
        <p>
          <a href={href({ page: "admin", view: { view: "call", id: i().call } })}>{m().openCall}</a>
        </p>
      </section>

      <Show when={i().comment !== null}>
        <TagForm ctx={props.ctx} item={i()} saving={saving()} lock={setSaving} saved={setItem} />
      </Show>

      <CloseForm ctx={props.ctx} item={i()} saving={saving()} lock={setSaving} saved={setItem} />

      <CallDetailView ctx={props.ctx} call={props.view.call} />
    </>
  );
}

/** File the comment under tags of the operator's choosing: one checkbox
 * per tag, the comment's own ticked. */
function TagForm(props: FormProps) {
  const m = () => props.ctx.m;
  const [outcome, setOutcome] = createSignal<Outcome | null>(null);
  // The operator's unsaved ticks, with the comment they were made on
  // (`commented_at`); null while the boxes are as the item has them. The
  // item is replaced by every save, the other form's too: a draft outlives
  // that, and is sent as tags for the comment it was made on, so the server
  // refuses it if the reply brought another comment.
  const [draft, setDraft] = createSignal<TagDraft | null>(null);
  const current = (): TagDraft =>
    draft() ?? { tags: props.item.tags, seen: props.item.commented_at };

  // Everything it needs is handed over: by the time the server answers, the
  // page it was started from may be gone.
  const save = action(function* (by: SaveBy, seen: string | null, tags: FeedbackTag[]) {
    by.lock("tags");
    try {
      const item = yield* call(tagItem(by.id, seen, tags, by.by));
      // Stored: the boxes are the item's again.
      setDraft(null);
      setOutcome({ done: by.m.tagsSaved });
      by.saved(item);
    } catch (error) {
      setOutcome({ error });
    }
  });

  return (
    <section class="admin-section" aria-labelledby="tags-title">
      <h3 id="tags-title">{m().tagsTitle}</h3>
      <p class="admin-note">{m().tagsIntro}</p>
      <form
        class="admin-filters"
        onSubmit={(e) => {
          e.preventDefault();
          const { tags: ticked, seen } = current();
          const tags = FEEDBACK_TAGS.filter((t) => ticked.includes(t));
          if (tags.length === 0) setOutcome({ done: m().tagsNeedOne });
          else void save(saveBy(props), seen, tags);
        }}
      >
        {/* Locked while a save is out: its answer replaces what is ticked. */}
        <fieldset class="admin-tags" aria-labelledby="tags-title" disabled={props.saving !== null}>
          <For each={FEEDBACK_TAGS}>
            {(t) => (
              <label>
                <input
                  type="checkbox"
                  name={`tag-${t}`}
                  checked={current().tags.includes(t)}
                  onChange={(e) => {
                    const on = e.currentTarget.checked;
                    const from = current();
                    const others = from.tags.filter((x) => x !== t);
                    setDraft({ tags: on ? [...others, t] : others, seen: from.seen });
                  }}
                />
                {m().tagName[t]}
              </label>
            )}
          </For>
        </fieldset>
        <p class="admin-actions">
          <button type="submit" class="chip chip-action" disabled={props.saving !== null}>
            {props.saving === "tags" ? m().saving : m().tagsSave}
          </button>
          <Done outcome={props.saving === "tags" ? null : outcome()} />
        </p>
      </form>
      <Failed ctx={props.ctx} outcome={props.saving === "tags" ? null : outcome()} />
    </section>
  );
}

/** Which of an item's forms is being saved. */
type Saving = "tags" | "close" | null;

/** What each of an item's forms is given. */
interface FormProps {
  ctx: AdminContext;
  item: QueueItem;
  saving: Saving;
  /** Lock both forms for the action that calls it. */
  lock: (saving: Saving) => void;
  /** The server stored a save and answered with the item as it now stands. */
  saved: (item: QueueItem) => void;
}

/** What a save takes with it from its form. */
interface SaveBy extends Pick<FormProps, "lock" | "saved"> {
  id: string;
  by: Credentials;
  m: AdminMessages;
}

/** For a handler: the form's props as they are now. */
function saveBy(form: FormProps): SaveBy {
  return {
    id: form.item.id,
    by: form.ctx.by,
    m: form.ctx.m,
    lock: form.lock,
    saved: form.saved,
  };
}

/** How a form's last save went: what to say, or the error it failed with. */
type Outcome = { done: string } | { error: unknown };

function Done(props: { outcome: Outcome | null }) {
  const text = () =>
    props.outcome !== null && "done" in props.outcome ? props.outcome.done : undefined;
  return (
    <Show when={text()}>
      {(said) => (
        <span class="admin-note" role="status">
          {said()}
        </span>
      )}
    </Show>
  );
}

function Failed(props: { ctx: AdminContext; outcome: Outcome | null }) {
  const error = () =>
    props.outcome !== null && "error" in props.outcome ? props.outcome.error : undefined;
  return (
    <Show when={error()}>
      {(e) => (
        <LoadFailure
          m={props.ctx.pub}
          // A 401 too: a form still here to show it was refused for a token
          // that another has replaced.
          words={{ ...adminWords(props.ctx), refusedElsewhere: false }}
          error={e()}
        />
      )}
    </Show>
  );
}

/** Ticks not yet saved, and the `commented_at` of the comment they are for. */
interface TagDraft {
  tags: readonly FeedbackTag[];
  seen: string | null;
}

/** A note and a fix not yet sent. */
interface CloseDraft {
  note: string;
  fixedBy: string;
}

/** Resolve or dismiss, with a note and what fixed it. */
function CloseForm(props: FormProps) {
  const m = () => props.ctx.m;
  const [outcome, setOutcome] = createSignal<Outcome | null>(null);
  // What the operator typed and has not sent; null while the fields are as
  // the item has them. The item is replaced by every save, the tags' too,
  // and a draft outlives that.
  const [draft, setDraft] = createSignal<CloseDraft | null>(null);
  const current = (): CloseDraft =>
    draft() ?? { note: props.item.note ?? "", fixedBy: props.item.fixed_by ?? "" };
  let noteBox: HTMLTextAreaElement | undefined;

  const send = action(function* (
    by: SaveBy,
    closing: "resolve" | "dismiss",
    body: { note: string; fixed_by?: string },
  ) {
    by.lock("close");
    try {
      const item = yield* call(closeItem(by.id, closing, body, by.by));
      // Stored: the fields are the item's again.
      setDraft(null);
      setOutcome({ done: by.m.closed(item.status) });
      by.saved(item);
    } catch (error) {
      setOutcome({ error });
    }
  });

  function close(closing: "resolve" | "dismiss") {
    const typed = current();
    const note = typed.note.trim();
    if (note === "") {
      noteBox?.focus();
      noteBox?.reportValidity();
      return;
    }
    const fix = typed.fixedBy.trim();
    void send(saveBy(props), closing, fix === "" ? { note } : { note, fixed_by: fix });
  }

  return (
    <section class="admin-section" aria-labelledby="close-title">
      <h3 id="close-title">{m().closeTitle}</h3>
      <p class="admin-note">{m().closeIntro}</p>
      <form
        class="admin-filters admin-close"
        onSubmit={(e) => {
          e.preventDefault();
          close("resolve");
        }}
      >
        <label class="admin-field admin-field-wide">
          <span>{m().closeNote}</span>
          {/* Both fields are locked while a save is out: its answer
              replaces what they hold. */}
          <textarea
            ref={noteBox}
            name="note"
            required
            rows={3}
            maxlength={2000}
            placeholder={m().closeNotePlaceholder}
            readonly={props.saving !== null}
            value={current().note}
            onInput={(e) => setDraft({ ...current(), note: e.currentTarget.value })}
          />
        </label>
        <label class="admin-field admin-field-wide">
          <span>{m().closeFixedBy}</span>
          <input
            name="fixed_by"
            maxlength={200}
            autocomplete="off"
            placeholder={m().closeFixedByPlaceholder}
            readonly={props.saving !== null}
            value={current().fixedBy}
            onInput={(e) => setDraft({ ...current(), fixedBy: e.currentTarget.value })}
          />
        </label>
        <p class="admin-actions">
          <button type="submit" class="chip chip-action" disabled={props.saving !== null}>
            {props.saving === "close" ? m().saving : m().resolve}
          </button>
          <button
            type="button"
            class="chip"
            disabled={props.saving !== null}
            onClick={() => close("dismiss")}
          >
            {m().dismiss}
          </button>
          <Done outcome={props.saving === "close" ? null : outcome()} />
        </p>
      </form>
      <Failed ctx={props.ctx} outcome={props.saving === "close" ? null : outcome()} />
    </section>
  );
}
