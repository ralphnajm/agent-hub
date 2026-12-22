// Claude in a turn, through pi-claude-code: each request runs `claude -p` with
// the user's login, and pi runs the tools. This adds what Hub needs around it:
// the found model list, what Claude says of the plan's limits, and the usage
// credits guard. The build patches the extension to call `hubClaude`
// (build.ts).
import { type Model, getSupportedThinkingLevels } from "@earendil-works/pi-ai";
import { discoverClaudeModels, getClaudeStatus } from "@earendil-works/pi-claude-code/src/claude-cli.ts";
import {
  CLAUDE_CODE_MODELS,
  type DiscoveredClaudeModel,
  modelFromDiscovery,
} from "@earendil-works/pi-claude-code/src/model-catalog.ts";
import type { Charged, LimitWindow, Limits, ModelInfo } from "./protocol.ts";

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
  return {
    rateLimit(info: RateLimitInfo) {
      const limits = fromRateLimit(info);
      refused = limits.limited === true;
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
