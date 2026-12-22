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
  accountId?: string;
  /** Unix milliseconds. */
  expires: number;
}

export interface Image {
  mediaType: string;
  /** Base64. */
  data: string;
}

export type Content = { type: "text"; text: string } | ({ type: "image" } & Image);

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
  /** The conversation so far, as `entry` messages gave it. */
  entries: SessionEntry[];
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
  | { type: "abort" };

export interface ModelInfo {
  /** `provider/model`. */
  id: string;
  name: string;
  efforts: string[];
}

export type FromHelper =
  | { type: "ready"; sessionId: string; model?: string; effort?: string; models: ModelInfo[] }
  | { type: "text_start" }
  | { type: "text"; delta: string }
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
  /** The provider's token is about to expire; answered with `token`. */
  | { type: "token_needed"; provider: string }
  | { type: "usage"; tokens: number; costUsd: number; context?: { used: number; max: number } }
  | { type: "compacted"; tokensBefore?: number; tokensAfter?: number }
  /** The turn is over and so is this process: always the last message. */
  | { type: "settled"; error?: string };
