// Synthetic backend data, typed by the page's own clients (src/api.ts and
// src/admin/api.ts) so a field the server's shape gains or loses breaks the
// suite's build. Nothing here is a real card ruling, user or host.

import type {
  CallDetail,
  CallRow,
  CallsPage,
  Failure,
  ItemView,
  QueueItem,
  QueuePage,
  Usage,
} from "../../src/admin/api";
import type { About, ApiReply, CallThread, Dashboard, FeedEntry, FeedPage } from "../../src/api";

export type AnswerReply = Extract<ApiReply, { kind: "answer" }>;

/** GET /api/about, with every public page served. */
export function about(over: Partial<About> = {}): About {
  return {
    program: "judgebot",
    repository: "https://source.example.test/judgebot",
    commit: "0123456789abcdef0123456789abcdef01234567",
    commit_url: "https://source.example.test/judgebot/commit/0123456",
    dirty: false,
    license: "AGPL-3.0-or-later",
    license_name: "GNU Affero General Public License v3.0 or later",
    license_url: "https://www.gnu.org/licenses/agpl-3.0.html",
    copyright: "Copyright 2026 the judgebot authors",
    operator_discord: "operator",
    operator_email: "operator@example.test",
    notice: "Free software under the AGPL.",
    freshness: { cr_version: "20261101", refreshed_secs_ago: 7200, last_refresh_failed: false },
    locale: "en",
    locales: ["en"],
    feed: true,
    ratings: true,
    public_feedback: false,
    stats: { cost: false, models: true },
    reply_depth: 3,
    ...over,
  };
}

/** An answer to a question just asked. */
export function answer(over: Partial<AnswerReply> = {}): AnswerReply {
  return {
    kind: "answer",
    answer: "Yes. Each instance of lifelink is redundant.",
    confidence: "high",
    source: "cr",
    cr_version: "20261101",
    citations: [
      {
        kind: "rule",
        label: "702.15f",
        url: "https://rules.example.test/R70215f",
        quote: "Multiple instances of lifelink on the same object are redundant.",
      },
    ],
    cards: [],
    call: "call-1",
    depth: 1,
    ...over,
  };
}

/** One public call. */
export function entry(over: Partial<FeedEntry> = {}): FeedEntry {
  return {
    id: "a",
    asked_at: "2026-12-14T15:30:00Z",
    interface: "discord",
    asker: "alice",
    question: "Does lifelink stack?",
    answer: "No. Multiple instances are redundant.",
    confidence: "high",
    source: "cr",
    cr_version: "20261101",
    citations: [],
    cards: [],
    ratings: {
      discord: { correct: 0, incorrect: 0 },
      web: { correct: 0, incorrect: 0 },
      judge: null,
    },
    retired: null,
    depth: 1,
    replies: 0,
    ...over,
  };
}

export function feedPage(entries: FeedEntry[], next: string | null = null): FeedPage {
  return { entries, next };
}

/** GET /api/calls/{id}. */
export function thread(over: Partial<CallThread> = {}): CallThread {
  return { ...entry(), ...over };
}

/** GET /api/stats. */
export function dashboard(over: Partial<Dashboard> = {}): Dashboard {
  return {
    from: "2026-11-15",
    to: "2026-12-14",
    questions: 12,
    askers: 3,
    interfaces: [
      { interface: "discord", questions: 8 },
      { interface: "web", questions: 4 },
    ],
    by_day: [
      { day: "2026-12-13", discord: 3, web: 1, mcp: 0, cli: 0, agent_session: 0, agent: 0 },
      { day: "2026-12-14", discord: 5, web: 3, mcp: 0, cli: 0, agent_session: 0, agent: 0 },
    ],
    outcomes: {
      answered: 10,
      ambiguous: 1,
      not_found: 1,
      out_of_scope: 0,
      refused: 0,
      failed: 0,
    },
    ratings: { discord: { correct: 3, incorrect: 1 }, web: { correct: 2, incorrect: 0 } },
    categories: [
      {
        category: "combat",
        name: "Combat",
        label: "Combat damage, blockers and trample",
        questions: 5,
      },
    ],
    cards: [{ id: "card-1", name: "Blood Artist", questions: 2 }],
    top_askers: [{ name: "alice", questions: 4 }],
    ...over,
  };
}

/** The admin token every admin spec signs in with. */
export const ADMIN_TOKEN = "e2e-admin-token-0123456789abcdef";

/** One stored call in the admin list. */
export function callRow(over: Partial<CallRow> = {}): CallRow {
  return {
    id: "a",
    asked_at: "2026-12-14T15:30:00Z",
    interface: "discord",
    asker: "alice",
    asker_id: "1001",
    private: false,
    question: "Does lifelink stack?",
    confidence: "high",
    retired: null,
    models: ["model-a"],
    usd: 0.0123,
    cost_estimated: false,
    ...over,
  };
}

export function callsPage(
  calls: CallRow[],
  next: string | null = null,
  models: string[] = ["model-a", "model-b"],
): CallsPage {
  return { calls, next, models };
}

/** GET /admin/api/calls/{id}. */
export function callDetail(over: Partial<CallDetail> = {}): CallDetail {
  return {
    id: "a",
    asked_at: "2026-12-14T15:30:00Z",
    interface: "discord",
    asker: "alice",
    asker_id: "1001",
    private: false,
    thread: "discord:500",
    locale: "en",
    session: null,
    reply_to: null,
    question: "Does lifelink stack?",
    answer: "No. Multiple instances are redundant.",
    confidence: "high",
    source: "cr",
    category: "keywords",
    cr_version: "20261101",
    citations: [],
    cards: [],
    retired: null,
    ratings: [],
    runs: [
      {
        id: "run-1",
        started_at: "2026-12-14T15:29:40Z",
        elapsed_ms: 20000,
        outcome: "answered",
        retried: false,
        tool_round: false,
        charges: [
          {
            stage: "synthesis",
            provider: "provider-a",
            model: "model-a",
            input_tokens: 9000,
            output_tokens: 400,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            usd: 0.0123,
            estimated: false,
          },
        ],
      },
    ],
    ...over,
  };
}

/** One feedback item. */
export function queueItem(over: Partial<QueueItem> = {}): QueueItem {
  return {
    id: "item-1",
    call: "a",
    status: "open",
    opened_at: "2026-12-14T16:00:00Z",
    resolved_at: null,
    note: null,
    fixed_by: null,
    score: "incorrect",
    comment: "It cites the wrong rule.",
    commented_at: "2026-12-14T16:00:00Z",
    tags: ["bad_citation"],
    tagged_by: "model",
    tag_wait: "none",
    rater_kind: "discord",
    rater: "1002",
    rater_name: "bob",
    judge: false,
    ip: null,
    user_agent: null,
    rated_at: "2026-12-14T16:00:00Z",
    interface: "discord",
    private: false,
    question: "Does lifelink stack?",
    retired: null,
    ...over,
  };
}

export function queuePage(items: QueueItem[], next: string | null = null): QueuePage {
  return { items, next };
}

/** GET /admin/api/queue/{id}. */
export function itemView(item: QueueItem, call: CallDetail = callDetail()): ItemView {
  return { item, call };
}

/** A failed call. */
export function failure(over: Partial<Failure> = {}): Failure {
  return {
    id: 1,
    at: "2026-12-14T15:30:00Z",
    thread: "discord:500",
    interface: "discord",
    asker: "alice",
    private: false,
    question: "Does lifelink stack?",
    error: "the model cited a rule that does not exist",
    first_rejection: "702.99z is not in the material",
    attempts: ["first attempt", "second attempt"],
    ...over,
  };
}

/** GET /admin/api/usage. */
export function usage(over: Partial<Usage> = {}): Usage {
  return {
    ...dashboard(),
    days: 30,
    private: 2,
    failed_calls: 1,
    usd: 1.5,
    spend_by_day: [{ day: "2026-12-14", usd: 1.5, llm_calls: 40 }],
    spend_by_month: [{ month: "2026-12", usd: 1.5, llm_calls: 40 }],
    budget: {
      period: "month",
      cap_usd: 5,
      recorded_at: "2026-12-14T00:00:00Z",
      period_start: "2026-12-01",
      spent_usd: 1.5,
      left_usd: 3.5,
    },
    run_stats: {
      runs: 12,
      usd: 1.4,
      estimated: 0,
      outcomes: [{ outcome: "answered", runs: 10 }],
      refused_at_cap: 0,
      by_model: [
        {
          provider: "provider-a",
          model: "model-a",
          requests: 20,
          input_tokens: 90000,
          output_tokens: 4000,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
          usd: 1.4,
          estimated: 0,
        },
      ],
      by_interface: [{ interface: "discord", runs: 12, usd: 1.4 }],
      by_stage: [{ stage: "synthesis", requests: 12, usd: 1.2 }],
      usd_per_answer: 0.14,
      latency: { runs: 10, p50_ms: 20000, p90_ms: 40000, max_ms: 50000, mean_ms: 24000 },
      most_expensive: [],
    },
    retired_calls: 0,
    lowest_rated: [],
    feedback: [],
    refresh_runs: [],
    refresh_runs_note: null,
    models: [
      { model: "model-a", answered: 8, extracted: 8 },
      { model: "model-b", answered: 4, extracted: 4 },
    ],
    ...over,
  };
}
