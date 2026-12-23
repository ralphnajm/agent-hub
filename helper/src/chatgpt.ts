// The ChatGPT plan as pi's `openai-codex` provider reaches it: where it is,
// and how it says what's left of its limits (the formats the Codex CLI reads).
// Only what's about the limits is read from an answer: they also carry the
// account's email and ids, which go nowhere.
import type { Limits, LimitWindow } from "./protocol.ts";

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
  return { windows, ...(paid ? { credits: paid } : {}) };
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
  return {
    windows: present([read("primary"), read("secondary")]),
    ...(plan ? { plan } : {}),
    ...(read_credits ? { credits: read_credits } : {}),
  };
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
  // Credits let work go on past the plan's limits.
  const limited =
    allowed === undefined ? undefined : !allowed && !(read_credits?.unlimited || read_credits?.has);
  const windows = present([read("primary"), read("secondary")]);
  const until = limited
    ? Math.max(0, ...windows.filter((window) => window.usedPercent >= 100).map((window) => window.resetsAt ?? 0))
    : 0;
  return {
    windows,
    complete: true,
    ...(plan ? { plan } : {}),
    ...(read_credits ? { credits: read_credits } : {}),
    ...(limited === undefined ? {} : { limited }),
    ...(until ? { until } : {}),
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
