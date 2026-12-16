// /dashboard: what the judge has been asked and how it went (#28), over the
// public questions only (GET /api/stats). The range and the filters are the
// address, so a view is a link like any other; one user's figures link to
// their answers, and the figures link into the feed.

import { createMemo, For, latest, Show, useContext } from "solid-js";
import { type Dashboard, fetchStats, type Interface } from "./api";
import { BotMessage, PersonAvatar } from "./Chat";
import { Arriving, LoadBoundary, publicWords } from "./LoadBoundary";
import type { Locale, Messages } from "./messages";
import { createOfferedModels, type OfferedModels } from "./offered";
import { href, type Route, RouterContext } from "./router";
import { answeredShare, DashboardSections, type StatsLinks, StatTiles } from "./Stats";

type DashboardRoute = Extract<Route, { page: "dashboard" }>;

/** The ranges offered, in days. */
export const RANGES = [7, 30, 90, 365] as const;
/** The range a report covers when the address names none. */
export const DEFAULT_DAYS = 30;

const FILTERS: readonly Interface[] = ["discord", "web", "mcp", "cli", "agent_session"];

/** Where the public figures link: the feed. */
const LINKS: StatsLinks = {
  interface: (i) => href({ page: "feed", interface: i }),
  user: (name) => href({ page: "user", name }),
  card: (name) => href({ page: "feed", q: name }),
};

export function DashboardPage(props: {
  m: Messages;
  locale: Locale | undefined;
  route: DashboardRoute;
  /** Whether the server shows models, and so takes a model filter. */
  models: boolean;
}) {
  const router = useContext(RouterContext);
  const m = () => props.m;
  const offered = createOfferedModels();
  const report = createMemo(() =>
    readReport(offered, {
      route: props.route,
      models: props.models,
      locale: props.locale,
      // The Dashboard tab clicked on the dashboard reads it again.
      visit: router.location().visit,
    }),
  );
  // A range or a filter is the address, and a new address waits for its
  // report. The heading and the chips do not: they show what was asked for,
  // while the report on screen stays, dimmed, until the next one lands.
  const asked = (): DashboardRoute => {
    const r = latest(router.route);
    return r.page === "dashboard" ? r : props.route;
  };
  const user = () => asked().user ?? "";
  const at = (change: Partial<DashboardRoute>): string => href({ ...asked(), ...change });
  const days = () => (asked().from === undefined ? (asked().days ?? DEFAULT_DAYS) : undefined);
  return (
    <section class="page dashboard">
      <header class="page-head">
        {/* No function child under a condition that reads ahead: its value
            can be gone while the child still draws (CONVENTIONS.md). */}
        <Show when={asked().user !== undefined}>
          <PersonAvatar name={user()} large={true} />
        </Show>
        <div>
          <h2>
            {asked().user === undefined ? m().dashboardTitle : m().dashboardUserTitle(user())}
          </h2>
          <Show
            when={asked().user !== undefined}
            fallback={<p class="page-intro">{m().dashboardIntro}</p>}
          >
            <p class="page-intro quick-links">
              <a href={href({ page: "user", name: user() })}>{m().userAnswers(user())}</a>
              <a href={at({ user: undefined })}>{m().everyone}</a>
            </p>
          </Show>
        </div>
      </header>

      <div class="stats-filters">
        <nav class="filters" aria-label={m().rangeLabel}>
          <For each={RANGES}>
            {(n) => (
              <a
                class="chip"
                href={at({
                  days: n === DEFAULT_DAYS ? undefined : n,
                  from: undefined,
                  to: undefined,
                })}
                aria-current={days() === n ? "page" : undefined}
              >
                {m().lastDays(n)}
              </a>
            )}
          </For>
        </nav>
        <nav class="filters" aria-label={m().filtersLabel}>
          <a
            class="chip"
            href={at({ interface: undefined })}
            aria-current={asked().interface === undefined ? "page" : undefined}
          >
            {m().feedAll}
          </a>
          <For each={FILTERS}>
            {(i) => (
              <a
                class="chip"
                href={at({ interface: i })}
                aria-current={asked().interface === i ? "page" : undefined}
              >
                {m().interfaceName[i]}
              </a>
            )}
          </For>
        </nav>
        <Show when={props.models}>
          <ModelChips
            m={m()}
            asked={asked()}
            names={offered.names(scopeOf(asked()), asked().model)}
          />
        </Show>
      </div>

      <Arriving>
        <LoadBoundary m={m()} words={publicWords(m())}>
          <Report m={m()} d={report()} />
        </LoadBoundary>
      </Arriving>
    </section>
  );
}

/** The model filter, when there is a model to offer. */
function ModelChips(props: { m: Messages; asked: DashboardRoute; names: readonly string[] }) {
  const at = (model: string | undefined) => href({ ...props.asked, model });
  return (
    <Show when={props.names.length > 0}>
      <nav class="filters" aria-label={props.m.modelFilterLabel}>
        <a
          class="chip"
          href={at(undefined)}
          aria-current={props.asked.model === undefined ? "page" : undefined}
        >
          {props.m.allModels}
        </a>
        <For each={props.names}>
          {(name) => (
            <a
              class="chip chip-mono"
              href={at(name)}
              aria-current={props.asked.model === name ? "page" : undefined}
            >
              {name}
            </a>
          )}
        </For>
      </nav>
    </Show>
  );
}

/** What a report covers, the model aside: the key its models are offered under. */
function scopeOf(route: DashboardRoute): string {
  return JSON.stringify({ ...route, model: undefined });
}

async function readReport(
  offered: OfferedModels,
  by: {
    route: DashboardRoute;
    models: boolean;
    locale: Locale | undefined;
    visit: number;
  },
): Promise<Dashboard> {
  const r = by.route;
  const report = await fetchStats(
    {
      days: r.from === undefined ? (r.days ?? DEFAULT_DAYS) : undefined,
      from: r.from,
      to: r.to,
      interface: r.interface,
      user: r.user,
      model: by.models ? r.model : undefined,
    },
    by.locale,
  );
  if (r.model === undefined) {
    offered.learn(
      scopeOf(r),
      (report.models ?? []).map((x) => x.model),
    );
  }
  return report;
}

function Report(props: { m: Messages; d: Dashboard }) {
  const m = () => props.m;
  return (
    <>
      <p class="stats-range">
        {m().rangeLine(props.d.from, props.d.to)}
        <Show when={props.d.window_days}>
          {(n) => <span class="stats-window"> {m().windowNote(n())}</span>}
        </Show>
      </p>
      <StatTiles
        items={[
          { label: m().statQuestions, value: m().count(props.d.questions) },
          { label: m().statAskers, value: m().count(props.d.askers) },
          ...(answeredShare(m(), props.d) === null
            ? []
            : [{ label: m().statAnswered, value: answeredShare(m(), props.d) ?? "" }]),
        ]}
      />
      <Show
        when={props.d.questions > 0}
        fallback={
          <BotMessage m={m()}>
            <p class="bubble bubble-bot">{m().dashboardEmpty}</p>
          </BotMessage>
        }
      >
        <DashboardSections m={m()} d={props.d} links={LINKS} />
      </Show>
    </>
  );
}
