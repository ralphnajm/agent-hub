// The ChatGPT plan as pi's `openai-codex` provider reaches it: where it is,
// and how it says what's left of its limits (the formats the Codex CLI reads).
// Only what's about the limits is read from an answer: they also carry the
// account's email and ids, which go nowhere.
import type { Limits, LimitWindow } from "./protocol.ts";
import type { Found, Search } from "./web.ts";

export const PROVIDER = "openai-codex";
export const BACKEND = "https://chatgpt.com/backend-api";
const AUTH = "https://auth.openai.com";
/** The checks' stand-in for both, on this machine and nowhere else. */
const STAND_IN = "AGENT_HUB_CHATGPT_URL";

export function standIn(env: Record<string, string | undefined> = process.env): string | undefined {
  const url = env[STAND_IN];
  if (!url) return undefined;
  const { hostname, protocol, origin } = new URL(url);
  // Anything else would send the user's sign-in there.
  return protocol === "http:" && (hostname === "127.0.0.1" || hostname === "localhost") ? origin : undefined;
}

/** Sends what's for OpenAI to the stand-in, when there is one. */
export function redirect(url: string): string {
  const to = standIn();
  if (!to) return url;
  for (const from of [AUTH, new URL(BACKEND).origin]) if (url.startsWith(`${from}/`)) return to + url.slice(from.length);
  return url;
}

export function redirectFetch() {
  if (!standIn()) return;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: string | URL | Request, init?: RequestInit) =>
    inner(typeof input === "string" || input instanceof URL ? redirect(String(input)) : input, init)) as typeof fetch;
}

/** Where the browser comes back to in the checks: a loopback address of each one's own. */
export function standInCallback(env: Record<string, string | undefined>) {
  const host = env.AGENT_HUB_CHATGPT_CALLBACK;
  if (standIn(env) && host?.startsWith("127.")) env.PI_OAUTH_CALLBACK_HOST = host;
}

type Object_ = Record<string, unknown>;
const object = (value: unknown): Object_ | undefined =>
  value && typeof value === "object" && !Array.isArray(value) ? (value as Object_) : undefined;
const number = (value: unknown) => {
  const read = typeof value === "number" ? value : typeof value === "string" && value.trim() ? Number(value) : NaN;
  return Number.isFinite(read) ? read : undefined;
};
const text = (value: unknown) => (typeof value === "string" && value ? value : undefined);
const flag = (value: unknown) =>
  value === true || value === "true" || value === "True" || value === "1"
    ? true
    : value === false || value === "false" || value === "False" || value === "0"
      ? false
      : undefined;

function window(id: LimitWindow["id"], percent: unknown, minutes: unknown, resets: unknown): LimitWindow | undefined {
  const usedPercent = number(percent);
  if (usedPercent === undefined) return undefined;
  const length = number(minutes);
  const at = number(resets);
  // An account without this window says nothing but zeros.
  if (usedPercent === 0 && !length && !at) return undefined;
  return { id, usedPercent, ...(length ? { minutes: length } : {}), ...(at ? { resetsAt: at } : {}) };
}

function credits(has: unknown, unlimited: unknown, balance: unknown): Limits["credits"] {
  const [some, all] = [flag(has), flag(unlimited)];
  if (some === undefined || all === undefined) return undefined;
  const left = number(balance);
  return { has: some, unlimited: all, ...(left === undefined ? {} : { balance: left }) };
}

const present = <T>(values: (T | undefined)[]) => values.filter((value): value is T => value !== undefined);

/** A report with a window used up says that the plan's limit is: past it the account may spend credits by itself. */
function full(limits: Limits): Limits {
  const used = limits.windows.filter((window) => window.usedPercent >= 100);
  if (used.length === 0) return limits;
  const until = Math.max(0, ...used.map((window) => window.resetsAt ?? 0));
  return { ...limits, limited: true, ...(until ? { until } : {}) };
}

/** The `x-codex-*` headers of a response. */
export function fromHeaders(headers: Record<string, string>): Limits | undefined {
  const read = (slot: LimitWindow["id"]) => {
    const name = (what: string) => headers[`x-codex-${slot}-${what}`];
    return window(slot, name("used-percent"), name("window-minutes"), name("reset-at"));
  };
  const windows = present([read("primary"), read("secondary")]);
  if (windows.length === 0) return undefined;
  const paid = credits(
    headers["x-codex-credits-has-credits"],
    headers["x-codex-credits-unlimited"],
    headers["x-codex-credits-balance"],
  );
  return full({ windows, ...(paid ? { credits: paid } : {}) });
}

/** When a refusal for the plan's limit says work goes on, in Unix seconds. */
function resets(error: Object_): number | undefined {
  const seconds = number(error.resets_in_seconds);
  return number(error.resets_at) ?? (seconds === undefined ? undefined : Math.round(Date.now() / 1000 + seconds));
}

/** The error of a request the plan's limit refused; nothing for any other. */
function refused(error: unknown): Limits | undefined {
  const read = object(error);
  if (!read || ![read.type, read.code].includes("usage_limit_reached")) return undefined;
  const plan = text(read.plan_type);
  const until = resets(read);
  return { windows: [], limited: true, ...(plan ? { plan } : {}), ...(until ? { until } : {}) };
}

/** A refused response's body. */
export function fromRefusal(body: string, headers: Record<string, string>): Limits | undefined {
  let error: unknown;
  try {
    error = object(JSON.parse(body))?.error;
  } catch {
    return undefined;
  }
  const limit = refused(error);
  return limit && { ...fromHeaders(headers), ...limit, windows: fromHeaders(headers)?.windows ?? [] };
}

/** An event of the response's stream, as the websocket sends them. */
export function fromEvent(data: unknown): Limits | undefined {
  const event = object(data);
  if (event?.type === "error") return refused(event.error ?? event);
  if (event?.type === "response.failed") return refused(object(event.response)?.error);
  if (event?.type !== "codex.rate_limits") return undefined;
  const limits = object(event.rate_limits);
  // Another limit than Codex's own, such as one model's.
  const other = text(event.metered_limit_name) ?? text(event.limit_name);
  if (other && other !== "codex") return undefined;
  const read = (slot: LimitWindow["id"]) => {
    const found = object(limits?.[slot]);
    return window(slot, found?.used_percent, found?.window_minutes, found?.reset_at);
  };
  const plan = text(event.plan_type);
  const paid = object(event.credits);
  const read_credits = paid && credits(paid.has_credits, paid.unlimited, paid.balance);
  return full({
    windows: present([read("primary"), read("secondary")]),
    ...(plan ? { plan } : {}),
    ...(read_credits ? { credits: read_credits } : {}),
  });
}

/** The whole answer of `wham/usage`. */
export function fromUsage(body: unknown): Limits {
  const answer = object(body);
  const rate = object(answer?.rate_limit);
  const read = (slot: LimitWindow["id"]) => {
    const found = object(rate?.[`${slot}_window`]);
    const seconds = number(found?.limit_window_seconds);
    return window(slot, found?.used_percent, seconds ? Math.ceil(seconds / 60) : undefined, found?.reset_at);
  };
  const plan = text(answer?.plan_type);
  const paid = object(answer?.credits);
  const read_credits = paid && credits(paid.has_credits, paid.unlimited, paid.balance);
  const allowed = flag(rate?.allowed);
  // Credits don't lift it: Hub holds there rather than spend them.
  return full({
    windows: present([read("primary"), read("secondary")]),
    complete: true,
    ...(plan ? { plan } : {}),
    ...(read_credits ? { credits: read_credits } : {}),
    ...(allowed === undefined ? {} : { limited: !allowed }),
  });
}

/** Why nothing is sent to ChatGPT at a used-up limit. */
export const HELD =
  "The ChatGPT plan's usage limit is used up, so Hub sends it nothing until it resets: that could spend credits";

/**
 * The used-up limit that holds requests to ChatGPT, since the account may then
 * spend credits by itself. `note` takes what the turn's requests say of the
 * plan's limits; `known` is what the app last heard before the turn.
 */
export function guard(known?: Limits) {
  let used = known;
  return {
    note(limits: Limits) {
      if (limits.limited) used = limits;
      // A report without windows says only that a request was refused.
      else if (limits.windows.length > 0) used = undefined;
    },
    /** The report that holds requests now, until its reset. */
    held: () => (used && !(used.until && used.until <= Date.now() / 1000) ? used : undefined),
  };
}

/** How long a search may take. */
const SEARCH_MS = 30_000;
const CHANGED = "ChatGPT's search answered in a way Hub doesn't know: it may have changed";

/** The answer of `codex/alpha/search`: its sources, and its text without the marks it cites them by. */
export function fromSearch(body: unknown): Found {
  const answer = object(body);
  const output = answer?.output;
  if (typeof output !== "string") throw new Error(CHANGED);
  const sources = (Array.isArray(answer?.results) ? answer.results : []).flatMap((result) => {
    const url = text(object(result)?.url);
    const title = text(object(result)?.title);
    return url ? [{ url, ...(title ? { title } : {}) }] : [];
  });
  return { sources, text: output.replace(/\uE200[^\uE201]*\uE201 ?/g, "") };
}

/** The search of the ChatGPT plan, at the address the Codex CLI searches at. */
export function searcher(of: {
  model: string;
  sessionId: string;
  access: () => Promise<string | undefined>;
  plan: ReturnType<typeof guard>;
}): Search {
  return async (query, domains, signal) => {
    if (of.plan.held()) throw new Error(HELD);
    const access = await of.access();
    if (!access) throw new Error("Hub isn't signed in to ChatGPT");
    const stop = AbortSignal.any([AbortSignal.timeout(SEARCH_MS), ...(signal ? [signal] : [])]);
    let response: Response;
    let body: unknown;
    try {
      response = await fetch(`${BACKEND}/codex/alpha/search`, {
        method: "POST",
        headers: {
          authorization: `Bearer ${access}`,
          "chatgpt-account-id": accountId(access) ?? "",
          originator: "pi",
          "content-type": "application/json",
        },
        // Never the conversation: the query is all a search is told.
        body: JSON.stringify({
          id: of.sessionId,
          model: of.model,
          commands: { search_query: [{ q: query, ...(domains ? { domains } : {}) }] },
          settings: { external_web_access: true },
          max_output_tokens: 4000,
        }),
        signal: stop,
      });
      body = response.ok ? await response.json().catch(() => undefined) : await response.body?.cancel();
    } catch (error) {
      if (signal?.aborted) throw new Error("Stopped");
      if (stop.aborted) throw new Error(`The search took longer than ${SEARCH_MS / 1000} s`);
      throw new Error(`The search didn't reach ChatGPT: ${error instanceof Error ? error.message : error}`);
    }
    if (response.status === 429) {
      if (!of.plan.held()) of.plan.note({ windows: [], limited: true });
      throw new Error("The ChatGPT plan's limit refused the search");
    }
    // The body of a failure isn't repeated: it may name the account.
    if (!response.ok) throw new Error(`ChatGPT's search answered ${response.status}`);
    return fromSearch(body);
  };
}

/** The account a token is for, as the backend asks for it. */
export function accountId(access: string): string | undefined {
  try {
    const claims = JSON.parse(Buffer.from(access.split(".")[1]!, "base64url").toString()) as Object_;
    return text(object(claims["https://api.openai.com/auth"])?.chatgpt_account_id);
  } catch {
    return undefined;
  }
}
