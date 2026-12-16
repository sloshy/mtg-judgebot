// /admin: every stored call, private ones included, newest first, with the
// filters the list takes (interface, asker, model, visibility, text).

import { createSignal, For, Show, useContext } from "solid-js";
import type { Interface } from "../api";
import { PersonAvatar } from "../Chat";
import { createDraft } from "../draft";
import { LoadBoundary, LoadFailure } from "../LoadBoundary";
import { withChosen } from "../offered";
import { createPages } from "../pages";
import { type AdminCallFilter, href, RouterContext } from "../router";
import { type AdminContext, adminWords } from "./Admin";
import { type CallRow, fetchCalls } from "./api";

const INTERFACES: readonly Interface[] = ["discord", "web", "mcp", "cli", "agent_session", "agent"];

export function CallsPage(props: { ctx: AdminContext; filter: AdminCallFilter }) {
  const router = useContext(RouterContext);
  const m = () => props.ctx.m;
  // The models a page of calls names, for the filter. Written where a page
  // lands and not derived from the list: the form must stand, with what is
  // typed into it, while the list is read and when it cannot be.
  const [models, setModels] = createSignal<readonly string[]>([]);
  const pages = createPages(
    () => ({
      filter: { ...props.filter },
      by: props.ctx.by,
      visit: router.location().visit,
    }),
    async ({ filter, by }, cursor) => {
      const page = await fetchCalls(filter, cursor, by);
      setModels(page.models);
      return { items: page.calls, next: page.next };
    },
  );

  return (
    <section class="page">
      <header class="page-head">
        <div>
          <h2>{m().callsTitle}</h2>
          <p class="page-intro">{m().callsIntro}</p>
        </div>
      </header>
      <Filters ctx={props.ctx} filter={props.filter} models={models()} />
      <LoadBoundary m={props.ctx.pub} words={adminWords(props.ctx)} on={router.location()}>
        <Show
          when={pages.items().length > 0}
          fallback={
            // A page whose every row the server left out (values it could
            // not read) is empty but has a next: not "no calls match".
            <Show when={!pages.hasMore()}>
              <p class="admin-empty">{m().callsEmpty}</p>
            </Show>
          }
        >
          <ul class="rows">
            <For each={pages.items()}>
              {(row) => (
                <li>
                  <Row ctx={props.ctx} row={row} />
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
              {pages.loading() ? m().loading : m().loadMore}
            </button>
          </p>
        </Show>
      </LoadBoundary>
    </section>
  );
}

/** The filters, as a form whose submission is a new address: a filtered
 * list is a link like any other. */
function Filters(props: { ctx: AdminContext; filter: AdminCallFilter; models: readonly string[] }) {
  const router = useContext(RouterContext);
  const m = () => props.ctx.m;
  let form: HTMLFormElement | undefined;
  const value = (name: string) => {
    const v = form?.elements.namedItem(name);
    return v instanceof HTMLInputElement || v instanceof HTMLSelectElement ? v.value.trim() : "";
  };
  const [text, setText] = createDraft(() => props.filter.q ?? "");
  const [where, setWhere] = createDraft(() => props.filter.interface ?? "");
  const [asker, setAsker] = createDraft(() => props.filter.asker ?? "");
  const [model, setModel] = createDraft(() => props.filter.model ?? "");
  const [visibility, setVisibility] = createDraft(() =>
    props.filter.private === undefined ? "" : String(props.filter.private),
  );
  // One list under one `<For>`, so the chosen model's option is the same
  // element before and after a page arrives, and the select keeps it.
  const models = () => withChosen(props.models, [props.filter.model, model()]);
  return (
    <form
      ref={form}
      class="admin-filters"
      onSubmit={(e) => {
        e.preventDefault();
        const asked = value("interface");
        const visibility = value("private");
        router.navigate(
          href({
            page: "admin",
            view: {
              view: "calls",
              filter: {
                interface: INTERFACES.find((i) => i === asked),
                asker: value("asker") || undefined,
                model: value("model") || undefined,
                private: visibility === "true" ? true : visibility === "false" ? false : undefined,
                q: value("q") || undefined,
              },
            },
          }),
        );
      }}
    >
      <label class="admin-field admin-field-wide">
        <span>{m().filterSearch}</span>
        <input
          name="q"
          type="search"
          value={text()}
          onInput={(e) => setText(e.currentTarget.value)}
          placeholder={m().filterSearchPlaceholder}
          maxlength={100}
          autocomplete="off"
        />
      </label>
      <label class="admin-field">
        <span>{m().filterInterface}</span>
        <select name="interface" value={where()} onChange={(e) => setWhere(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={INTERFACES}>{(i) => <option value={i}>{m().interfaceName[i]}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterAsker}</span>
        <input
          name="asker"
          value={asker()}
          onInput={(e) => setAsker(e.currentTarget.value)}
          placeholder={m().filterAskerPlaceholder}
          maxlength={100}
          autocomplete="off"
        />
      </label>
      <label class="admin-field">
        <span>{m().filterModel}</span>
        <select name="model" value={model()} onChange={(e) => setModel(e.currentTarget.value)}>
          <option value="">{m().any}</option>
          <For each={models()}>{(model) => <option value={model}>{model}</option>}</For>
        </select>
      </label>
      <label class="admin-field">
        <span>{m().filterVisibility}</span>
        <select
          name="private"
          value={visibility()}
          onChange={(e) => setVisibility(e.currentTarget.value)}
        >
          <option value="">{m().any}</option>
          <option value="true">{m().onlyPrivate}</option>
          <option value="false">{m().onlyPublic}</option>
        </select>
      </label>
      <p class="admin-actions">
        <button type="submit" class="chip chip-action">
          {m().applyFilters}
        </button>
        <a
          onClick={() => {
            setText("");
            setWhere("");
            setAsker("");
            setModel("");
            setVisibility("");
          }}
          class="chip"
          href={href({ page: "admin", view: { view: "calls", filter: {} } })}
        >
          {m().clearFilters}
        </a>
      </p>
    </form>
  );
}

/** Who asked: the username, else the Discord id, else anonymous. */
export function askerText(m: AdminContext["m"], asker: string | null, id: string | null): string {
  if (asker !== null) return `@${asker}`;
  if (id !== null) return m.askerId(id);
  return m.anonymous;
}

/** One call as a line linking to its page: who, the question, then where,
 * when, its visibility, its models and its cost. */
function Row(props: { ctx: AdminContext; row: CallRow }) {
  const m = () => props.ctx.m;
  return (
    <a
      class="row admin-row"
      href={href({ page: "admin", view: { view: "call", id: props.row.id } })}
    >
      <span class="row-line">
        <PersonAvatar name={props.row.asker} />
        <span class="row-question">{props.row.question}</span>
        <span class="row-facts">
          <span class="badge">{m().interfaceName[props.row.interface]}</span>
          <Show when={props.row.private}>
            <span class="tag-private">{m().privateTag}</span>
          </Show>
          <Show when={props.row.retired}>
            <span class="tag-retired">{m().retiredTag}</span>
          </Show>
          <span>{askerText(m(), props.row.asker, props.row.asker_id)}</span>
          <time datetime={props.row.asked_at}>{m().when(props.row.asked_at)}</time>
          <span>
            {props.row.usd === null ? m().noRun : m().usd(props.row.usd, props.row.cost_estimated)}
          </span>
          <Show when={props.row.models.length > 0}>
            <span class="admin-models">{props.row.models.join(", ")}</span>
          </Show>
        </span>
      </span>
    </a>
  );
}
