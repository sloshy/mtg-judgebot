// /admin/feedback: the feedback queue (#27, docs/DECISIONS.md D38, D50).
// Every rating given a comment, newest first, with the filters the queue
// takes; what is tagged spam, harassment or junk is listed only when asked
// for. /admin/feedback/<id>: one item, its comment beside the call's full
// material, the form that files it under tags and the form that closes it.

import { createSignal, For, Match, Show, Switch, useContext } from "solid-js";
import { failed, type Interface, succeeded } from "../api";
import { BotMessage, Message, Notice, PersonAvatar, Typing } from "../Chat";
import { createLoad } from "../load";
import {
  type AdminQueueFilter,
  FEEDBACK_TAGS,
  type FeedbackTag,
  href,
  QUEUE_STATUSES,
  RATER_KINDS,
  RouterContext,
} from "../router";
import { type AdminContext, ReadFailure } from "./Admin";
import {
  closeItem,
  fetchItem,
  fetchQueue,
  type ItemView,
  type QueueItem,
  type Read,
  tagItem,
} from "./api";
import { CallDetailView } from "./Call";

const INTERFACES: readonly Interface[] = ["discord", "web", "mcp", "cli", "agent_session", "agent"];

export function FeedbackPage(props: { ctx: AdminContext; filter: AdminQueueFilter }) {
  const m = () => props.ctx.m;
  const [items, setItems] = createSignal<QueueItem[]>([]);
  const [next, setNext] = createSignal<string | null>(null);
  const [failure, setFailure] = createSignal<Read<unknown> | null>(null);
  const [loading, setLoading] = createSignal(false);
  let latest = 0;

  /** What a page of this queue is read with. */
  const asking = () => ({ filter: { ...props.filter }, token: props.ctx.token, m: props.ctx.m });

  async function load(by: ReturnType<typeof asking>, cursor?: string) {
    const mine = ++latest;
    if (cursor === undefined) {
      setItems([]);
      setNext(null);
      setFailure(null);
    }
    setLoading(true);
    const page = await fetchQueue(by.filter, cursor, by.token, by.m);
    if (mine !== latest) return;
    setLoading(false);
    if (page.ok) {
      setItems((had) => (cursor === undefined ? page.value.items : [...had, ...page.value.items]));
      setNext(page.value.next);
      setFailure(null);
    } else {
      setFailure(page);
    }
  }
  const first = createLoad(asking, (by) => load(by));

  return (
    <section class="page">
      <header class="page-head">
        <div>
          <h2>{m().feedbackTitle}</h2>
          <p class="page-intro">{m().feedbackIntro}</p>
        </div>
      </header>
      <Filters ctx={props.ctx} filter={props.filter} />
      <Show when={!first.loading} fallback={<Typing m={props.ctx.pub} loading={true} />}>
        <Show
          when={items().length > 0}
          fallback={
            // A page whose every item the server left out (values it could
            // not read) is empty but has a next: not "nothing here".
            <Show when={failure() === null && !next()}>
              <p class="admin-empty">{m().feedbackEmpty}</p>
            </Show>
          }
        >
          <ul class="rows">
            <For each={items()}>
              {(item) => (
                <li>
                  <Row ctx={props.ctx} item={item} />
                </li>
              )}
            </For>
          </ul>
        </Show>
      </Show>
      <Show when={failure()}>{(f) => <ReadFailure ctx={props.ctx} read={f()} />}</Show>
      <Show when={next()}>
        {(cursor) => (
          <p class="more">
            <button
              type="button"
              class="button-quiet"
              disabled={loading()}
              onClick={() => void load(asking(), cursor())}
            >
              {loading() ? m().loading : m().loadMoreFeedback}
            </button>
          </p>
        )}
      </Show>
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
        <select name="status" value={props.filter.status ?? ""}>
          <option value="">{m().any}</option>
          <For each={QUEUE_STATUSES}>{(s) => <option value={s}>{m().statusName[s]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterTag}</span>
        <select name="tag" value={props.filter.tag ?? ""}>
          <option value="">{m().any}</option>
          <For each={FEEDBACK_TAGS}>{(t) => <option value={t}>{m().tagName[t]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterInterface}</span>
        <select name="interface" value={props.filter.interface ?? ""}>
          <option value="">{m().any}</option>
          <For each={INTERFACES}>{(i) => <option value={i}>{m().interfaceName[i]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterRater}</span>
        <select name="rater" value={props.filter.rater ?? ""}>
          <option value="">{m().any}</option>
          <For each={RATER_KINDS}>{(k) => <option value={k}>{m().raterName[k]}</option>}</For>
        </select>
      </label>
      <label class="admin-check">
        <input type="checkbox" name="unwanted" checked={props.filter.unwanted === true} />
        {m().filterUnwanted}
      </label>
      <p class="admin-actions">
        <button type="submit" class="chip chip-action">
          {m().applyFilters}
        </button>
        <a class="chip" href={href({ page: "admin", view: { view: "feedback", filter: {} } })}>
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
  const read = createLoad(
    () => ({ id: props.id, token: props.ctx.token, m: props.ctx.m }),
    (by) => fetchItem(by.id, by.token, by.m),
  );
  // Only onto the item it changed: a reply that lands once the page shows
  // another item is not that item's.
  const changed = (item: QueueItem) => {
    const r = read();
    if (r?.ok && r.value.item.id === item.id) read.set({ ok: true, value: { ...r.value, item } });
  };
  return (
    <section class="page">
      <p class="back">
        <a href={href({ page: "admin", view: { view: "feedback", filter: { status: "open" } } })}>
          <span aria-hidden="true">←</span>
          {m().backToFeedback}
        </a>
      </p>
      <Switch fallback={<Typing m={props.ctx.pub} loading={true} />}>
        {/* Keyed on the item's id, not the value: closing or tagging the item
            replaces the value and its forms keep their confirmations, while
            another item (a jump through history) starts with fresh forms. */}
        <Match when={succeeded(read())}>
          {(view) => (
            <Show when={view().item.id} keyed>
              {(_id) => <Item ctx={props.ctx} view={view()} changed={changed} />}
            </Show>
          )}
        </Match>
        <Match when={failed(read())}>
          {(f) => (
            <Show when={f().status === 404} fallback={<ReadFailure ctx={props.ctx} read={f()} />}>
              <BotMessage m={props.ctx.pub}>
                <Notice tone="note" title={m().itemMissingTitle}>
                  <p>{f().message}</p>
                </Notice>
              </BotMessage>
            </Show>
          )}
        </Match>
      </Switch>
    </section>
  );
}

/** The rater's comment as their message, the item's facts, the forms that
 * tag and close it, then the call whole. */
function Item(props: { ctx: AdminContext; view: ItemView; changed: (item: QueueItem) => void }) {
  const m = () => props.ctx.m;
  const i = () => props.view.item;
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
        <TagForm ctx={props.ctx} item={i()} tagged={props.changed} />
      </Show>

      <CloseForm ctx={props.ctx} item={i()} closed={props.changed} />

      <CallDetailView ctx={props.ctx} call={props.view.call} />
    </>
  );
}

/** File the comment under tags of the operator's choosing: one checkbox
 * per tag, the comment's own ticked. */
function TagForm(props: { ctx: AdminContext; item: QueueItem; tagged: (item: QueueItem) => void }) {
  const m = () => props.ctx.m;
  const [saving, setSaving] = createSignal(false);
  const [done, setDone] = createSignal<string | null>(null);
  const [failure, setFailure] = createSignal<Read<unknown> | null>(null);
  // The operator's unsaved ticks, with the comment they were made on
  // (`commented_at`); null while the boxes are as the item has them. The
  // item is replaced by every save, the other form's too: a draft outlives
  // that, and is sent as tags for the comment it was made on, so the server
  // refuses it if the reply brought another comment.
  const [draft, setDraft] = createSignal<TagDraft | null>(null);
  const current = (): TagDraft =>
    draft() ?? { tags: props.item.tags, seen: props.item.commented_at };

  async function save() {
    const { tags: ticked, seen } = current();
    const tags = FEEDBACK_TAGS.filter((t) => ticked.includes(t));
    setFailure(null);
    if (tags.length === 0) {
      setDone(m().tagsNeedOne);
      return;
    }
    setSaving(true);
    setDone(null);
    const r = await tagItem(props.item.id, seen, tags, props.ctx.token, m());
    setSaving(false);
    if (r.ok) {
      setDone(m().tagsSaved);
      // Stored: the boxes are the item's again.
      setDraft(null);
      props.tagged(r.value);
    } else {
      setFailure(r);
    }
  }

  return (
    <section class="admin-section" aria-labelledby="tags-title">
      <h3 id="tags-title">{m().tagsTitle}</h3>
      <p class="admin-note">{m().tagsIntro}</p>
      <form
        class="admin-filters"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {/* Locked while a save is out: its answer replaces what is ticked. */}
        <fieldset class="admin-tags" aria-labelledby="tags-title" disabled={saving()}>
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
          <button type="submit" class="chip chip-action" disabled={saving()}>
            {saving() ? m().saving : m().tagsSave}
          </button>
          <Show when={done()}>
            {(text) => (
              <span class="admin-note" role="status">
                {text()}
              </span>
            )}
          </Show>
        </p>
      </form>
      <Show when={failure()}>{(f) => <ReadFailure ctx={props.ctx} read={f()} />}</Show>
    </section>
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
function CloseForm(props: {
  ctx: AdminContext;
  item: QueueItem;
  closed: (item: QueueItem) => void;
}) {
  const m = () => props.ctx.m;
  const [saving, setSaving] = createSignal(false);
  const [done, setDone] = createSignal<string | null>(null);
  const [failure, setFailure] = createSignal<Read<unknown> | null>(null);
  // What the operator typed and has not sent; null while the fields are as
  // the item has them. The item is replaced by every save, the tags' too,
  // and a draft outlives that.
  const [draft, setDraft] = createSignal<CloseDraft | null>(null);
  const current = (): CloseDraft =>
    draft() ?? { note: props.item.note ?? "", fixedBy: props.item.fixed_by ?? "" };
  let noteBox: HTMLTextAreaElement | undefined;

  async function close(closing: "resolve" | "dismiss") {
    const typed = current();
    const text = typed.note.trim();
    if (text === "") {
      noteBox?.focus();
      noteBox?.reportValidity();
      return;
    }
    setSaving(true);
    setDone(null);
    setFailure(null);
    const fix = typed.fixedBy.trim();
    const r = await closeItem(
      props.item.id,
      closing,
      fix === "" ? { note: text } : { note: text, fixed_by: fix },
      props.ctx.token,
      m(),
    );
    setSaving(false);
    if (r.ok) {
      setDone(m().closed(r.value.status));
      // Stored: the fields are the item's again.
      setDraft(null);
      props.closed(r.value);
    } else {
      setFailure(r);
    }
  }

  return (
    <section class="admin-section" aria-labelledby="close-title">
      <h3 id="close-title">{m().closeTitle}</h3>
      <p class="admin-note">{m().closeIntro}</p>
      <form
        class="admin-filters admin-close"
        onSubmit={(e) => {
          e.preventDefault();
          void close("resolve");
        }}
      >
        <label class="admin-field admin-field-wide">
          <span>{m().closeNote}</span>
          {/* Both fields are locked while a close is out: its answer
              replaces what they hold. */}
          <textarea
            ref={noteBox}
            name="note"
            required
            rows={3}
            maxlength={2000}
            placeholder={m().closeNotePlaceholder}
            readonly={saving()}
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
            readonly={saving()}
            value={current().fixedBy}
            onInput={(e) => setDraft({ ...current(), fixedBy: e.currentTarget.value })}
          />
        </label>
        <p class="admin-actions">
          <button type="submit" class="chip chip-action" disabled={saving()}>
            {saving() ? m().saving : m().resolve}
          </button>
          <button
            type="button"
            class="chip"
            disabled={saving()}
            onClick={() => void close("dismiss")}
          >
            {m().dismiss}
          </button>
          <Show when={done()}>
            {(text) => (
              <span class="admin-note" role="status">
                {text()}
              </span>
            )}
          </Show>
        </p>
      </form>
      <Show when={failure()}>{(f) => <ReadFailure ctx={props.ctx} read={f()} />}</Show>
    </section>
  );
}
