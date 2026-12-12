// Every string the admin pages show, one catalog per locale, as the public
// page's (../messages.ts): a new locale is one more object `satisfies
// AdminMessages`, and TypeScript names every message it is missing. What the
// server writes (an error's `message`, a citation's `label`) comes as sent.

import type { Interface } from "../api";
import type { Locale } from "../messages";
import type { FeedbackTag, QueueStatus, RaterKind } from "../router";

export type AdminMessages = {
  /** The bar's name for the admin pages. */
  title: string;
  /** The tabs, and their accessible name. */
  navLabel: string;
  navCalls: string;
  navFeedback: string;
  navFailures: string;
  navUsage: string;

  /** No token in the address or this tab. */
  noTokenTitle: string;
  noToken: string;
  /** The server refused the token. */
  badTokenTitle: string;
  badToken: string;
  /** The command that prints the address with the token. */
  adminUrlCommand: string;

  /** Replies the page makes itself when the server's is missing. */
  unreachable: string;
  strangeReply: (status: number) => string;
  errorTitle: string;
  maintenanceTitle: string;
  missingTitle: string;
  pageMissing: string;

  callsTitle: string;
  callsIntro: string;
  /** The filters: their labels, the "any" choice, the private choice. */
  filterSearch: string;
  filterSearchPlaceholder: string;
  filterInterface: string;
  filterAsker: string;
  filterAskerPlaceholder: string;
  filterModel: string;
  filterVisibility: string;
  any: string;
  onlyPrivate: string;
  onlyPublic: string;
  applyFilters: string;
  clearFilters: string;
  callsEmpty: string;
  loadMore: string;
  loading: string;

  /** Each interface's name. */
  interfaceName: Record<Interface, string>;
  /** The tag on a private call. */
  privateTag: string;
  publicTag: string;
  retiredTag: string;
  anonymous: string;
  /** A Discord asker known by id only (forgotten names are anonymous). */
  askerId: (id: string) => string;
  /** A cost in US dollars, and one that includes a worst-case estimate. */
  usd: (usd: number, estimated: boolean) => string;
  /** No run, so no cost (an agent session). */
  noRun: string;
  /** When something happened, from an RFC 3339 time. */
  when: (iso: string) => string;
  /** A day (`YYYY-MM-DD`). */
  day: (iso: string) => string;

  backToCalls: string;
  callMissingTitle: string;
  /** The heading over a call's stored facts, and each fact's name. */
  factsTitle: string;
  factAsked: string;
  factInterface: string;
  factAsker: string;
  factVisibility: string;
  factThread: string;
  factLocale: string;
  factSession: string;
  /** A reply: the call it replies to, linked. */
  factReplyTo: string;
  openParent: string;
  factCategory: string;
  factRules: string;
  factRetired: string;
  ratingsTitle: (count: number) => string;
  ratingsEmpty: string;
  /** One rating: the rater's id, the score and whether a judge gave it. */
  ratingLine: (user: string, score: Rating, judge: boolean) => string;
  runsTitle: string;
  runsEmpty: string;
  /** A run's lead line: its outcome, length and the retry / tool round. */
  runLine: (outcome: string, ms: number, retried: boolean, toolRound: boolean) => string;
  /** A billed request's line: stage, provider/model, tokens. */
  stageName: Record<"extraction" | "synthesis" | "tool_round" | "embedding" | "tagging", string>;
  tokens: (input: number | null, output: number | null) => string;

  feedbackTitle: string;
  feedbackIntro: string;
  feedbackEmpty: string;
  loadMoreFeedback: string;
  filterStatus: string;
  filterTag: string;
  /** The checkbox that also lists spam, harassment and junk. */
  filterUnwanted: string;
  filterRater: string;
  /** Each status, tag, kind of rater and score by name. */
  statusName: Record<QueueStatus, string>;
  tagName: Record<FeedbackTag, string>;
  raterName: Record<RaterKind, string>;
  scoreName: Record<Rating, string>;
  /** A comment with no tag yet, or an item whose comment is gone. */
  noTags: string;
  /** A comment the tagging model has not tagged yet. */
  tagPending: string;
  /** A comment the tagging model could not tag: the operator's to tag. */
  tagFailed: string;
  /** Who a comment's tags are from. */
  taggedBy: Record<"rater" | "model" | "operator", string>;
  /** Who rated: a Discord user id, or a web session with the name given. */
  raterText: (kind: RaterKind, rater: string, name: string | null) => string;
  judgeTag: string;
  backToFeedback: string;
  itemMissingTitle: string;
  /** The item page's sections and facts. */
  /** An item whose rating has no comment (any more). */
  commentNone: string;
  /** The tagging form. */
  tagsTitle: string;
  tagsIntro: string;
  tagsSave: string;
  tagsSaved: string;
  /** Saving with no tag ticked. */
  tagsNeedOne: string;
  itemTitle: string;
  factStatus: string;
  factRating: string;
  factRater: string;
  factOpened: string;
  factRated: string;
  factClosed: string;
  factNote: string;
  factFixedBy: string;
  factAddress: string;
  factUserAgent: string;
  openCall: string;
  /** The closing form. */
  closeTitle: string;
  closeIntro: string;
  closeNote: string;
  closeNotePlaceholder: string;
  closeFixedBy: string;
  closeFixedByPlaceholder: string;
  resolve: string;
  dismiss: string;
  saving: string;
  closed: (status: QueueStatus) => string;
  /** The usage page's queue section. */
  queueCountsTitle: string;
  queueCountLine: (open: number, resolved: number, dismissed: number) => string;

  failuresTitle: string;
  failuresIntro: string;
  failuresEmpty: string;
  failureError: string;
  failureRejection: string;
  failureAttempt: (n: number) => string;

  usageTitle: string;
  usageIntro: string;
  /** The window's choices, and their accessible name. */
  windowLabel: string;
  lastDays: (days: number) => string;
  statQuestions: string;
  statPrivate: string;
  statFailed: string;
  statSpend: string;
  statRuns: string;
  statRunSpend: string;
  statPerAnswer: string;
  /** The budget: its heading, each fact's name, each period's name, and
   * the note for a per-process cap. */
  budgetTitle: string;
  budgetPeriod: string;
  budgetCap: string;
  budgetStart: string;
  budgetSpent: string;
  budgetLeft: string;
  periodName: Record<"process" | "day" | "month", string>;
  budgetProcess: string;
  /** No serving process has recorded its period and cap yet. */
  budgetUnknown: string;
  /** The spend chart: its title and a bar's hover text. */
  chartTitle: string;
  chartBar: (day: string, usd: string, calls: number) => string;
  /** Under the chart: what its tallest bar stands for. */
  chartMax: (usd: string) => string;
  /** The ledger's months, each line's figures. */
  byMonthTitle: string;
  month: (month: string) => string;
  monthLine: (usd: string, calls: number) => string;
  /** The runs: the heading, the note under an asker filter, the refusals. */
  usageRunsTitle: string;
  runsPerAsker: string;
  refusedAtCap: (n: number) => string;
  byModelTitle: string;
  modelLine: (requests: number, tokens: string, estimated: number) => string;
  outcomesTitle: string;
  byInterfaceTitle: string;
  byStageTitle: string;
  /** A count of runs or requests and what they cost. */
  spendLine: (n: number, unit: "runs" | "requests", usd: string) => string;
  latencyTitle: string;
  latencyLine: (l: { runs: number; p50_ms: number; p90_ms: number; max_ms: number }) => string;
  expensiveTitle: string;
  /** A dear run's line: where, how it ended, when. */
  expensiveLine: (iface: string, outcome: string, when: string) => string;
  /** A run that left no question to show. */
  noQuestion: string;
  retiredCalls: (n: number) => string;
  lowestTitle: string;
  lowestLine: (score: number, ratings: number) => string;
  refreshTitle: string;
  refreshLine: (r: { trigger: string; process: string; outcome: string }) => string;
  refreshFailedSteps: (steps: readonly string[]) => string;
  nothingYet: string;
};

/** A rating's score. */
type Rating = "correct" | "incorrect";

const dateTime = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeStyle: "short" });
const dateOnly = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeZone: "UTC" });
const count = new Intl.NumberFormat("en");

export const en = {
  title: "Admin",
  navLabel: "Admin pages",
  navCalls: "Calls",
  navFeedback: "Feedback",
  navFailures: "Failures",
  navUsage: "Dashboard",

  noTokenTitle: "Token needed",
  noToken:
    "These pages need the admin token. Open the address this command prints, on the machine that runs judgebot:",
  badTokenTitle: "Token refused",
  badToken:
    "The server refused this token, which may have changed. Open the address this command prints:",
  adminUrlCommand: "judge-cli admin-url",

  unreachable: "The server is unreachable. Is judgebot running with --admin?",
  strangeReply: (status) =>
    `The server sent an unexpected reply (HTTP ${status}). Please try again.`,
  errorTitle: "Error",
  maintenanceTitle: "Maintenance",
  missingTitle: "Page not found",
  pageMissing: "There is nothing at this address.",

  callsTitle: "Calls",
  callsIntro: "Every stored call, private ones included, newest first.",
  filterSearch: "Text",
  filterSearchPlaceholder: "Question, answer or username",
  filterInterface: "Interface",
  filterAsker: "Asker",
  filterAskerPlaceholder: "Username or Discord id",
  filterModel: "Model",
  filterVisibility: "Visibility",
  any: "Any",
  onlyPrivate: "Private only",
  onlyPublic: "Public only",
  applyFilters: "Filter",
  clearFilters: "Clear",
  callsEmpty: "No calls match.",
  loadMore: "Show older calls",
  loading: "Loading…",

  interfaceName: {
    discord: "Discord",
    web: "Web",
    mcp: "MCP",
    cli: "judge-cli",
    agent_session: "Agent session",
    agent: "Agent",
  },
  privateTag: "Private",
  publicTag: "Public",
  retiredTag: "Retired",
  anonymous: "Anonymous",
  askerId: (id) => `Discord user ${id}`,
  usd: (usd, estimated) => `$${usd.toFixed(4)}${estimated ? " (at most)" : ""}`,
  noRun: "no run",
  when: (iso) => {
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? iso : dateTime.format(d);
  },
  day: (iso) => {
    const d = new Date(`${iso}T00:00:00Z`);
    return Number.isNaN(d.getTime()) ? iso : dateOnly.format(d);
  },

  backToCalls: "Calls",
  callMissingTitle: "Call not found",
  factsTitle: "Details",
  factAsked: "Asked",
  factInterface: "Interface",
  factAsker: "Asker",
  factVisibility: "Visibility",
  factThread: "Thread",
  factLocale: "Language",
  factSession: "Agent session",
  factReplyTo: "Reply to",
  openParent: "Open the call it replies to",
  factCategory: "Category",
  factRules: "Comprehensive Rules",
  factRetired: "Retired",
  ratingsTitle: (n) => (n === 1 ? "1 rating" : `${n} ratings`),
  ratingsEmpty: "Not rated.",
  ratingLine: (user, score, judge) =>
    `${user}: ${{ correct: "correct", incorrect: "incorrect" }[score]}${judge ? " (judge)" : ""}`,
  runsTitle: "Run",
  runsEmpty:
    "No run is recorded. Agent sessions have none, and neither do calls from before runs were recorded.",
  runLine: (outcome, ms, retried, toolRound) =>
    [
      outcome.replaceAll("_", " "),
      `${(ms / 1000).toFixed(1)} s`,
      ...(retried ? ["retried"] : []),
      ...(toolRound ? ["looked up rules"] : []),
    ].join(" · "),
  stageName: {
    extraction: "Extraction",
    synthesis: "Synthesis",
    tool_round: "Tool round",
    embedding: "Embedding",
    tagging: "Tagging",
  },
  tokens: (input, output) =>
    input === null || output === null
      ? "no usage reported"
      : `${count.format(input)} in · ${count.format(output)} out`,

  feedbackTitle: "Feedback",
  feedbackIntro:
    "Ratings that came with a comment, newest first. Comments that are only spam, harassment or junk are left out unless you ask for them.",
  feedbackEmpty: "No feedback matches.",
  loadMoreFeedback: "Show older feedback",
  filterStatus: "Status",
  filterTag: "Tag",
  filterUnwanted: "Also what is only spam, harassment or junk",
  filterRater: "Rater",
  statusName: { open: "Open", resolved: "Resolved", dismissed: "Dismissed" },
  tagName: {
    correction: "Correction",
    additional_context: "Additional context",
    bad_citation: "Citation",
    wrong_card: "Wrong card",
    misread_question: "Misread the question",
    wrong_refusal: "Shouldn't have refused",
    outdated: "Outdated",
    spam: "Spam",
    harassment: "Harassment",
    junk: "Junk",
    other: "Other",
  },
  raterName: { discord: "Discord", web: "Web" },
  scoreName: { correct: "Correct", incorrect: "Incorrect" },
  noTags: "Not tagged",
  tagPending: "Waiting for tags",
  tagFailed: "Could not be tagged",
  taggedBy: {
    rater: "chosen by the rater",
    model: "tagged by the model",
    operator: "tagged by you",
  },
  raterText: (kind, rater, name) =>
    kind === "discord"
      ? `Discord user ${rater}`
      : `${name ?? "Anonymous"} (web session ${rater.replace(/^web:/, "").slice(0, 8)})`,
  judgeTag: "Judge",
  backToFeedback: "Feedback",
  itemMissingTitle: "Feedback not found",
  commentNone: "No comment.",
  tagsTitle: "Tags",
  tagsIntro:
    "What this comment is filed under. Your tags replace the ones it has and stay until the rater writes a new comment.",
  tagsSave: "Save tags",
  tagsSaved: "Tags saved.",
  tagsNeedOne: "Tick at least one tag.",
  itemTitle: "Item",
  factStatus: "Status",
  factRating: "Rating now",
  factRater: "Rater",
  factOpened: "Opened",
  factRated: "Rated",
  factClosed: "Closed",
  factNote: "Note",
  factFixedBy: "Fixed by",
  factAddress: "Address",
  factUserAgent: "Browser",
  openCall: "Open the call",
  closeTitle: "Close this item",
  closeIntro: "Note what you found and what you changed.",
  closeNote: "Note",
  closeNotePlaceholder: "What was wrong, and what was done",
  closeFixedBy: "Fixed by",
  closeFixedByPlaceholder: "A commit, a notes.yaml entry, an alias",
  resolve: "Resolve",
  dismiss: "Dismiss",
  saving: "Saving…",
  closed: (status) => (status === "dismissed" ? "Dismissed." : "Resolved."),
  queueCountsTitle: "Feedback queue",
  queueCountLine: (open, resolved, dismissed) =>
    `${open} open · ${resolved} resolved · ${dismissed} dismissed`,

  failuresTitle: "Failures",
  failuresIntro:
    "Failed calls that need looking into, kept for 30 days, with the question, the error and what the model sent.",
  failuresEmpty: "No failed calls.",
  failureError: "Error",
  failureRejection: "First attempt rejected",
  failureAttempt: (n) => `Attempt ${n}`,

  usageTitle: "Dashboard",
  usageIntro: "Every question, private ones included, and what it cost.",
  windowLabel: "Window",
  lastDays: (days) => (days >= 365 ? "A year" : `${days} days`),
  statQuestions: "Questions",
  statPrivate: "Private",
  statFailed: "Failed calls",
  statSpend: "Spend",
  statRuns: "Runs",
  statRunSpend: "Spend on runs",
  statPerAnswer: "Per answer",
  budgetTitle: "Budget",
  budgetPeriod: "Period",
  budgetCap: "Cap",
  budgetStart: "Since",
  budgetSpent: "Spent",
  budgetLeft: "Left",
  periodName: { process: "Each process", day: "The UTC day", month: "The UTC month" },
  budgetProcess:
    "Each process counts its own spend against the cap from its start, so there is no shared figure to show.",
  budgetUnknown:
    "No budget settings are recorded yet. They appear once judgebot has run on this release.",
  chartTitle: "Spend per day (USD)",
  chartBar: (day, usd, calls) =>
    `${day}: ${usd} · ${calls} model ${calls === 1 ? "call" : "calls"}`,
  chartMax: (usd) => `highest: ${usd}`,
  byMonthTitle: "Spend per month",
  month: (month) => {
    const d = new Date(`${month}-01T00:00:00Z`);
    return Number.isNaN(d.getTime())
      ? month
      : new Intl.DateTimeFormat("en", { month: "long", year: "numeric", timeZone: "UTC" }).format(
          d,
        );
  },
  monthLine: (usd, calls) =>
    `${usd} · ${count.format(calls)} model ${calls === 1 ? "call" : "calls"}`,
  usageRunsTitle: "Runs",
  runsPerAsker:
    "Runs are not counted per asker, because a question that was not answered records no asker. Clear the asker filter to see them.",
  refusedAtCap: (n) =>
    n === 0
      ? "The spend cap refused no run."
      : `The spend cap refused ${count.format(n)} ${n === 1 ? "run" : "runs"}.`,
  byModelTitle: "By model",
  modelLine: (requests, tokens, estimated) =>
    `${requests} ${requests === 1 ? "request" : "requests"} · ${tokens}${estimated > 0 ? ` · ${estimated} priced at worst case` : ""}`,
  outcomesTitle: "By outcome",
  byInterfaceTitle: "By interface",
  byStageTitle: "By stage",
  spendLine: (n, unit, usd) => `${count.format(n)} ${n === 1 ? unit.slice(0, -1) : unit} · ${usd}`,
  latencyTitle: "Time to answer",
  latencyLine: (l) =>
    `median ${(l.p50_ms / 1000).toFixed(1)} s · 90th percentile ${(l.p90_ms / 1000).toFixed(1)} s · slowest ${(l.max_ms / 1000).toFixed(1)} s · ${count.format(l.runs)} answered`,
  expensiveTitle: "Most expensive runs",
  expensiveLine: (iface, outcome, when) => `${iface} · ${outcome.replaceAll("_", " ")} · ${when}`,
  noQuestion: "No question kept",
  retiredCalls: (n) => `${n} ${n === 1 ? "call is" : "calls are"} retired.`,
  lowestTitle: "Lowest rated",
  lowestLine: (score, ratings) =>
    `score ${score.toFixed(2)} · ${ratings} ${ratings === 1 ? "rating" : "ratings"}`,
  refreshTitle: "Data refreshes",
  refreshLine: (r) => `${r.outcome} · ${r.trigger} · ${r.process}`,
  refreshFailedSteps: (steps) => `Failed: ${steps.join(", ")}`,
  nothingYet: "Nothing yet.",
} satisfies AdminMessages;

const CATALOGS: Record<Locale, AdminMessages> = { en };

export function adminMessages(locale: Locale): AdminMessages {
  return CATALOGS[locale];
}
