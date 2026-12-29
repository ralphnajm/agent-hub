// What the app and the helper say to each other: one JSON object a line, on
// stdin (from the app) and stdout (from the helper). `crates/ar-pi` is the
// other side; change both together.
import type { ThinkingLevel } from "@earendil-works/pi-agent-core";
import type { SessionEntry } from "@earendil-works/pi-coding-agent";

/** A tool the app runs: declared to the model as it is here. */
export interface AppTool {
  name: string;
  description: string;
  /** A JSON schema. */
  inputSchema: Record<string, unknown>;
  /** Not declared to the model until its `tool_search` finds it. */
  searched?: boolean;
}

/** The access token of a provider's sign-in. The app keeps the refresh token. */
export interface Token {
  provider: string;
  access: string;
  /** Unix milliseconds. */
  expires: number;
}

/** A sign-in as it's made or refreshed, for the app to keep. */
export interface SignedIn {
  access: string;
  refresh: string;
  /** Unix milliseconds. */
  expires: number;
}

/** What `--sign-in` says as it goes, a line each. */
export type SignInStep =
  | { type: "url"; url: string }
  | { type: "code"; url: string; code: string }
  | ({ type: "done" } & SignedIn)
  | { type: "failed"; error: string };

/** One window of a plan's limits. */
export interface LimitWindow {
  /** `primary` or `secondary` of ChatGPT's (`<limit>.primary` of one beside the plan's); Claude's by its name, such as `five_hour`. */
  id: string;
  /** The limit it's of, when that's not the plan's own but one beside it, such as a model's. */
  name?: string;
  /** What users call it, when `minutes` doesn't say. */
  label?: string;
  usedPercent: number;
  /** How long it is. */
  minutes?: number;
  /** Unix seconds. */
  resetsAt?: number;
}

/** The banked resets of the plan's limits. */
export interface Resets {
  available: number;
  /** A digest of the account they're of, to redeem one only for that account. */
  account?: string;
  /** Each one, when they could be listed. */
  credits?: {
    id: string;
    title?: string;
    /** Unix seconds. */
    expiresAt?: number;
    /** It resets the plan's limits, which `--reset` can ask for. */
    known: boolean;
  }[];
}

/** What `--reset` is given on stdin. */
export interface Redeem {
  access: string;
  account?: string;
  /** The reset to redeem; the next one when left out. */
  credit?: string;
  /** Asked again with the same key, a reset is spent once. */
  key: string;
}

/** What `--reset` answers. */
export type Redeemed =
  | { outcome: "reset" | "already_redeemed" | "nothing_to_reset" | "no_credit" | "other_account" }
  /** The token was refused. */
  | { refused: true };

/** What a plan says about its limits: of `--usage`, and of `limits` during a turn. */
export interface Limits {
  plan?: string;
  windows: LimitWindow[];
  /** Every window there is, rather than the ones it changes. */
  complete?: boolean;
  credits?: { has: boolean; unlimited: boolean; balance?: number };
  /** Whether the plan refuses work, when it says, and until when (Unix seconds). */
  limited?: boolean;
  until?: number;
  /** Of `--usage` only, when they could be read. */
  resets?: Resets;
}

/** A request charged to usage credits, which the plan's limits were to cover. */
export interface Charged {
  /** When the limit it went past resets (Unix seconds). */
  until?: number;
}

/** Claude Code, for turns on its models. */
export interface Claude {
  /** The `claude` command of the settings. */
  command: string;
  /** The found models, as each one's `detail` gave it. */
  models: unknown[];
  /** Nothing is kept of its models yet: ask Claude Code for them. */
  discover?: boolean;
}

export interface Image {
  mediaType: string;
  /** Base64. */
  data: string;
}

export type Content = { type: "text"; text: string } | ({ type: "image" } & Image);

/** The app's answer to `bash_run`, as JSON text; where the output is comes before, as `tool_progress`. */
export interface Ran {
  /** How much of the output is the call's. */
  bytes: number;
  /** The exit code; none for one that still runs. */
  code?: number;
  timedOut?: boolean;
  /** Something it started still runs. */
  left?: boolean;
  /** The user stopped it. */
  stopped?: boolean;
  /** It still runs, as the app's process `id`, after so long; `waiting` when that's for a message. */
  handed?: { id: string; after: string; waiting: boolean };
}

/** A bot's own thread. */
export interface Bot {
  /** What it's told of itself. */
  prompt: string;
  handoff: {
    /** What it's asked before its conversation is compacted; its reply is the summary. */
    request: string;
    /** The context, in tokens, past which it is. */
    threshold: number;
    /** Compact before this turn's message, however small the context: it has run long enough. */
    due?: boolean;
  };
}

/** The first message: what the turn runs with. */
export interface Open {
  type: "open";
  cwd: string;
  /** pi's own folder, in the app's data; `~/.pi` is never used. */
  agentDir: string;
  /** Kept the same for a conversation, which keeps the provider's prompt cache. */
  sessionId?: string;
  /** `provider/model`; the first one there is when left out. */
  model?: string;
  effort?: ThinkingLevel;
  systemPrompt: string;
  tools: AppTool[];
  token?: Token;
  claude?: Claude;
  /** ChatGPT's used-up limit as the app last heard of it: nothing is sent there until it resets. */
  usedUp?: Limits;
  /** The conversation so far, as `entry` messages gave it. */
  entries: SessionEntry[];
  /** For a bot's own thread. */
  bot?: Bot;
  /** It reads and doesn't change, as a ticket's planner does: no tools that edit files. */
  readOnly?: boolean;
}

export type FromApp =
  | Open
  /** Starts the turn; once per process. */
  | { type: "prompt"; text: string; images?: Image[] }
  /** A message for the running turn, answered with `steered`, or not at all when the turn settles first. */
  | { type: "steer"; id: string; text: string; images?: Image[] }
  /** Asks for a steered message back; answered with `steered` too. */
  | { type: "recall"; id: string }
  | { type: "tool_progress"; id: string; text: string }
  | { type: "tool_result"; id: string; content: Content[]; isError?: boolean }
  | { type: "token"; token: Token }
  /** The answer to `token_needed` when there's none to give. */
  | { type: "token_failed"; provider: string; error: string }
  /**
   * The answer to `handoff`: what the bot is told of itself from here on, and what stands for the compacted part of
   * its conversation when it wrote something.
   */
  | { type: "handoff_done"; prompt: string; summary?: string }
  | { type: "abort" };

export interface ModelInfo {
  /** `provider/model`. */
  id: string;
  name: string;
  efforts: string[];
  /** What a turn needs to run it again, for the app to keep and give back. */
  detail?: string;
}

export type FromHelper =
  | { type: "ready"; sessionId: string; model?: string; effort?: string; models: ModelInfo[] }
  | { type: "text_start" }
  | { type: "text"; delta: string }
  /** The reply being written is started over, as after a failed request: what was said and thought of it is gone. */
  | { type: "dropped" }
  | { type: "thinking_start" }
  | { type: "thinking"; delta: string }
  /** A tool starts, whoever runs it. */
  | { type: "tool_start"; id: string; name: string; args: unknown }
  | { type: "tool_end"; id: string; output: string; isError: boolean }
  /** The app is to run its tool `name`, and answer with `tool_result`. */
  | { type: "tool_call"; id: string; name: string; args: unknown }
  /** The answer to `tool_call` isn't needed any more. */
  | { type: "tool_cancel"; id: string }
  /** An entry pi added to the conversation, to store and give back in `open`. */
  | { type: "entry"; format: number; entry: SessionEntry }
  | { type: "steered"; id: string; taken: boolean }
  /**
   * The provider's token is about to expire, or was refused (`refused` is when that one expires); answered with
   * `token` or `token_failed`.
   */
  | { type: "token_needed"; provider: string; refused?: number }
  /** `provider` is whose plan's they are: ChatGPT's when left out. */
  | { type: "limits"; limits: Limits; provider?: string; charged?: Charged }
  /** Without `context` for a request beside the conversation, such as a bot's handoff. */
  | { type: "usage"; tokens: number; costUsd: number; context?: { used: number; max: number } }
  | { type: "compacted"; tokensBefore?: number; tokensAfter?: number }
  /**
   * A bot's conversation is about to be compacted, or has run long enough to start over: `text` is what it wrote for
   * after, none when it couldn't. Answered with `handoff_done`.
   */
  | { type: "handoff"; text?: string }
  /** The turn is over and so is this process: always the last message. `passing` when trying again can help. */
  | { type: "settled"; error?: string; passing?: Passing };

/** Why the model's provider failed the turn: it couldn't be reached, or answered with an error of its own. */
export type Passing = "unreachable" | "busy";
