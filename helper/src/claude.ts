// Claude in a turn, through pi-claude-code: each request runs `claude -p` with
// the user's login, and pi runs the tools. This adds what Hub needs around it:
// the found model list, what Claude says of the plan's limits, the usage
// credits guard, and the search of the plan. The build patches the extension to call `hubClaude`
// (build.ts).
import { mkdirSync } from "node:fs";
import { createInterface } from "node:readline";
import { type Model, getSupportedThinkingLevels } from "@earendil-works/pi-ai";
import {
  discoverClaudeModels,
  getClaudeStatus,
  killProcessTree,
  spawnCommand,
} from "@earendil-works/pi-claude-code/src/claude-cli.ts";
import {
  CLAUDE_CODE_MODELS,
  type DiscoveredClaudeModel,
  modelFromDiscovery,
} from "@earendil-works/pi-claude-code/src/model-catalog.ts";
import type { Charged, LimitWindow, Limits, ModelInfo } from "./protocol.ts";
import type { Found, Search } from "./web.ts";

export const PROVIDER = "claude-code";

/** A model as the app lists it. `detail` is what a later turn needs to run it without asking Claude again. */
function info(model: Model<string>, row?: DiscoveredClaudeModel): ModelInfo {
  return {
    id: `${PROVIDER}/${model.id}`,
    name: model.name.replace(/ \(Claude Code\)$/, ""),
    efforts: getSupportedThinkingLevels(model).filter((level) => level !== "off" && level !== "minimal"),
    detail: row && JSON.stringify(row),
  };
}

/** The models of the found `rows`, each once. Also tells the extension how each is asked for. */
export function models(rows: DiscoveredClaudeModel[]): ModelInfo[] {
  const found = new Map<string, ModelInfo>();
  const listed = rows.map((row) => [modelFromDiscovery(row), row] as const);
  for (const [model, row] of listed) if (!found.has(model.id)) found.set(model.id, info(model, row));
  // The extension's own list is behind Claude Code's: the found one takes its place.
  if (listed.length > 0) CLAUDE_CODE_MODELS.splice(0, CLAUDE_CODE_MODELS.length, ...listed.map(([model]) => model));
  return [...found.values()];
}

/** Whether Claude Code is signed in to a Claude plan: a login that bills per token isn't run. */
async function onPlan() {
  const status = await getClaudeStatus(process.env);
  return status.loggedIn && status.subscription;
}

/** For a readiness check: the extension's own models, when there's a plan to run them on. */
export async function listed(): Promise<ModelInfo[]> {
  return (await onPlan()) ? CLAUDE_CODE_MODELS.map((model) => info(model)) : [];
}

/** The account's models, as Claude Code lists them; takes about a second. */
export async function discover(): Promise<DiscoveredClaudeModel[]> {
  try {
    return (await onPlan()) ? await discoverClaudeModels(process.env) : [];
  } catch (error) {
    console.error(`Claude Code's models couldn't be listed: ${error instanceof Error ? error.message : error}`);
    return [];
  }
}

/** A `rate_limit_event`'s `rate_limit_info`. */
export interface RateLimitInfo {
  status?: string;
  resetsAt?: number;
  isUsingOverage?: boolean;
  overageStatus?: string;
  unifiedWindows?: Record<string, { utilization?: number; resetsAt?: number }>;
}

/** What users call Claude Code's windows, as `ar_claude::usage` has them. */
const LABELS: Record<string, string> = {
  five_hour: "5-hour",
  seven_day: "Weekly",
  seven_day_opus: "Weekly Opus",
  seven_day_sonnet: "Weekly Sonnet",
  seven_day_oauth_apps: "Weekly apps",
  seven_day_overage_included: "Weekly included models",
};

/** What a `rate_limit_event` says of the plan: its windows, and whether requests are refused. */
export function fromRateLimit(info: RateLimitInfo): Limits {
  const windows: LimitWindow[] = Object.entries(info.unifiedWindows ?? {}).map(([id, window]) => ({
    id,
    label: LABELS[id] ?? id.replaceAll("_", " "),
    usedPercent: (window.utilization ?? 0) * 100,
    resetsAt: window.resetsAt,
  }));
  // Past the limit with usage credits paying, Claude Code goes on: that's no refusal.
  const overage = info.isUsingOverage || info.overageStatus?.startsWith("allowed");
  const limited = info.status === "rejected" && !overage;
  return { windows, limited, until: limited ? info.resetsAt : undefined };
}

const CHARGED =
  "Claude Code billing: a request was charged to Claude usage credits instead of your plan limits. Hub stopped, " +
  "and starts no further Claude turn until the limit resets. To stay on plan limits only, turn off usage credits " +
  "at claude.ai/settings/usage.";

/** What the patched extension calls, on `globalThis.hubClaude`. */
export function hooks(report: (limits: Limits, charged?: Charged) => void) {
  let charged = false;
  let refused = false;
  let full = false;
  return {
    /** Whether a request now could be refused, or paid from usage credits. */
    usedUp: () => charged || refused || full,
    rateLimit(info: RateLimitInfo) {
      const limits = fromRateLimit(info);
      refused = limits.limited === true;
      if (limits.windows.length > 0) full = limits.windows.some((window) => window.usedPercent >= 100);
      charged ||= info.isUsingOverage === true;
      report(limits, info.isUsingOverage ? { until: info.resetsAt } : undefined);
    },
    /** Before each request: none follows a charged one, whatever pi still wants to ask. */
    gate() {
      if (charged) throw new Error(CHARGED);
    },
    /** A request's error, as the turn says it. pi retries none that names a quota. */
    error: (message: string) => (refused ? `Claude Code plan limit (quota exceeded): ${message}` : message),
  };
}

/** How long naming a chat may take. */
const TITLE_MS = 40_000;

/** What Haiku answers `prompt` on the plan `command` is signed in to; nothing without one. */
export async function title(command: string, prompt: string): Promise<string> {
  process.env.PI_CLAUDE_CODE_COMMAND = command;
  if (!(await onPlan())) return "";
  const args = ["-p", "--model", "haiku", "--tools", "", "--setting-sources", "", "--strict-mcp-config"];
  args.push("--disable-slash-commands", "--no-session-persistence", "--output-format", "text", "--", prompt);
  const env = planEnvironment(process.env);
  const child = spawnCommand(command, args, { cwd: process.cwd(), env, stdio: ["ignore", "pipe", "ignore"] });
  const timer = setTimeout(() => killProcessTree(child), TITLE_MS);
  const ended = new Promise<number | null>((resolve, reject) => child.once("close", resolve).once("error", reject));
  let said = "";
  child.stdout!.setEncoding("utf8").on("data", (text: string) => (said += text));
  try {
    const code = await ended;
    if (code !== 0) throw new Error(`Claude Code didn't name the chat (exit ${code ?? "by a signal"})`);
    return said;
  } finally {
    clearTimeout(timer);
  }
}

/** How long a search may take. */
const SEARCH_MS = 60_000;
const ASK = "Call WebSearch exactly once with the query and allowed_domains you're given, unchanged. Then answer: done.";

/** The environment of a request beside a turn's: nothing that bills anywhere but the plan, and nothing of the user's added to it. */
export function planEnvironment(env: Record<string, string | undefined>): Record<string, string> {
  const other = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY"];
  const set = [...other, "ANTHROPIC_FOUNDRY_API_KEY"].filter((name) => env[name] && !/^(0|false|no|off)$/i.test(env[name]!));
  if (set.length > 0) throw new Error(`Hub doesn't ask Claude with ${set.join(" or ")} set: it wouldn't use your Claude plan`);
  const kept = Object.entries(env).filter(
    (entry): entry is [string, string] =>
      entry[1] !== undefined && !["ANTHROPIC_API_KEY", "CLAUDE_CODE_EXTRA_BODY"].includes(entry[0].toUpperCase()),
  );
  return {
    ...Object.fromEntries(kept),
    DISABLE_AUTOUPDATER: "1",
    DISABLE_ERROR_REPORTING: "1",
    CLAUDE_CODE_DISABLE_AUTO_MEMORY: "1",
    CLAUDE_CODE_DISABLE_CLAUDE_MDS: "1",
    CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL: "1",
    CLAUDE_CODE_MAX_RETRIES: "0",
  };
}

type Line = {
  type?: string;
  subtype?: string;
  is_error?: boolean;
  result?: unknown;
  apiKeySource?: string;
  rate_limit_info?: RateLimitInfo;
  message?: { content?: unknown };
  tool_use_result?: unknown;
};

/** What `WebSearch` gave: the links of its results, and what it wrote about them. */
export function fromToolResult(result: unknown): Found | undefined {
  const rows = (result as { results?: unknown } | undefined)?.results;
  if (!Array.isArray(rows)) return undefined;
  const sources: Found["sources"] = [];
  const text: string[] = [];
  for (const row of rows) {
    if (typeof row === "string") text.push(row);
    const links = (row as { content?: unknown } | null)?.content;
    for (const link of Array.isArray(links) ? links : []) {
      const { title, url } = link as { title?: unknown; url?: unknown };
      if (typeof url === "string") sources.push({ url, ...(typeof title === "string" ? { title } : {}) });
    }
  }
  return { sources, text: text.join("\n\n") };
}

/**
 * The search of the Claude plan: a short `claude -p` of its own with only
 * `WebSearch` on, run by Haiku, as Claude Code searches. It loads no settings,
 * MCP servers or skills, keeps no session, and stays in the helper's process
 * group, so whatever ends the helper ends it. `folder` is empty, and stays so.
 */
export function searcher(of: { command: string; folder: string; plan: ReturnType<typeof hooks> }): Search {
  return async (query, domains, signal) => {
    of.plan.gate();
    if (of.plan.usedUp()) throw new Error("The Claude plan's limit is used up, so Hub doesn't search");
    const env = planEnvironment(process.env);
    signal?.throwIfAborted();
    mkdirSync(of.folder, { recursive: true });
    const args = ["-p", "--model", "haiku", "--tools", "WebSearch", "--allowedTools", "WebSearch"];
    args.push("--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence");
    args.push("--system-prompt", ASK, "--output-format", "stream-json", "--verbose");
    const child = spawnCommand(of.command, args, { cwd: of.folder, env, stdio: ["pipe", "pipe", "ignore"] });
    const stop = AbortSignal.any([AbortSignal.timeout(SEARCH_MS), ...(signal ? [signal] : [])]);
    const kill = () => killProcessTree(child);
    stop.addEventListener("abort", kill, { once: true });
    const failed = new Promise<never>((_, reject) => child.once("error", reject));
    let found: Found | undefined;
    let why: string | undefined;
    const answer = async () => {
      // It may be gone before it reads: what it said tells.
      child.stdin!.on("error", () => {});
      child.stdin!.end(JSON.stringify({ query, ...(domains ? { allowed_domains: domains } : {}) }));
      let asked = 0;
      for await (const text of createInterface({ input: child.stdout!, crlfDelay: Infinity })) {
        let line: Line;
        try {
          line = JSON.parse(text);
        } catch {
          continue;
        }
        const blocks = Array.isArray(line.message?.content) ? (line.message.content as Record<string, unknown>[]) : [];
        if (line.type === "system" && line.subtype === "init" && line.apiKeySource && line.apiKeySource !== "none") {
          why = "Claude Code would search with an API key, which is billed apart from your plan";
          break;
        }
        if (line.type === "rate_limit_event" && line.rate_limit_info) {
          of.plan.rateLimit(line.rate_limit_info);
          // Charged: nothing more is asked, and the turn's next request fails on it.
          if (line.rate_limit_info.isUsingOverage) {
            why = "The search was charged to Claude usage credits";
            break;
          }
        }
        if (line.type === "assistant") {
          // One search: a second isn't waited for.
          asked += blocks.filter((block) => block.type === "tool_use").length;
          if (asked > 1) break;
        }
        if (line.type === "user") {
          const block = blocks.find((block) => block.type === "tool_result");
          if (block?.is_error) why = String(block.content).slice(0, 300);
          else found ??= fromToolResult(line.tool_use_result);
        }
        if (line.type === "result") {
          if (line.is_error && !found) why ??= String(line.result ?? line.subtype).split("\n")[0]!.slice(0, 300);
          break;
        }
      }
    };
    try {
      await Promise.race([answer(), failed]);
    } catch (error) {
      why = error instanceof Error ? error.message : String(error);
    } finally {
      stop.removeEventListener("abort", kill);
      kill();
      if (child.exitCode === null && child.signalCode === null) {
        await new Promise((ended) => (child.once("exit", ended), child.once("error", ended)));
      }
    }
    if (signal?.aborted) throw new Error("Stopped");
    if (of.plan.usedUp() && why) throw new Error(`The search stopped at the Claude plan's limit: ${why}`);
    if (found) return found;
    if (stop.aborted) throw new Error(`The search took longer than ${SEARCH_MS / 1000} s`);
    throw new Error(why ? `The search failed: ${why}` : "Claude Code ended without searching: it may have changed");
  };
}
