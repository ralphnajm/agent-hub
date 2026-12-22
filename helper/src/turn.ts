// One turn: opens the conversation from the app's stored entries, runs the
// prompt until pi settles, and exits. Nothing is kept on disk.
import { createInterface } from "node:readline";
import { tmpdir } from "node:os";
import type { AssistantMessage } from "@earendil-works/pi-ai";
import { registerBunOAuthFlows } from "@earendil-works/pi-ai/bun-oauth";
import {
  CURRENT_SESSION_VERSION,
  type AgentSession,
  type AgentSessionEvent,
  createAgentSessionFromServices,
  createAgentSessionServices,
  createToolSearchExtension,
  type ExtensionFactory,
  ModelRuntime,
  type SessionEntry,
  SessionManager,
  SettingsManager,
  type ToolDefinition,
} from "@earendil-works/pi-coding-agent";
import { AppCredentials } from "./credentials.ts";
import { prepare } from "./environment.ts";
import { FAKE_MODEL, fakeProvider } from "./fake.ts";
import { skillFolders, withImports } from "./instructions.ts";
import type { AppTool, Content, FromApp, FromHelper, Image, ModelInfo, Open } from "./protocol.ts";

/** pi's own tools, always in this order: the provider's cache depends on it. */
const TOOLS = ["read", "write", "edit", "grep", "find", "ls", "bash"];
const SEARCH = "tool_search";
const CLAUDE = "claude-code";
const NO_MODEL = "Hub has no model to run on yet";

async function runtime(credentials: AppCredentials) {
  const runtime = await ModelRuntime.create({ credentials, modelsPath: null, allowModelNetwork: false });
  if (process.env[FAKE_MODEL]) runtime.registerNativeProvider(fakeProvider());
  return runtime;
}

/** The models a turn can run on now. The plans' own come with their sign-ins. */
function offered(runtime: ModelRuntime): ModelInfo[] {
  return runtime.getModels("fake").map((model) => ({
    id: `${model.provider}/${model.id}`,
    name: model.name,
    efforts: model.reasoning ? ["low", "medium", "high"] : [],
  }));
}

export async function models(): Promise<ModelInfo[]> {
  prepare(process.env, tmpdir());
  return offered(await runtime(new AppCredentials(() => {})));
}

/** pi has no event for each entry it adds, so this wraps the one method they all go through. */
export function onEntry(manager: SessionManager, added: (entry: SessionEntry) => void) {
  const inner = manager as unknown as { _appendEntry?: (entry: SessionEntry) => void };
  const append = inner._appendEntry;
  if (typeof append !== "function") throw new Error("pi changed: SessionManager._appendEntry is gone");
  inner._appendEntry = (entry) => {
    append.call(manager, entry);
    added(entry);
  };
}

const blocks = (content: Content[]) =>
  content.map((block) =>
    block.type === "text" ? block : { type: "image" as const, data: block.data, mimeType: block.mediaType },
  );
const images = (images: Image[] | undefined) =>
  images?.map(({ mediaType, data }) => ({ type: "image" as const, data, mimeType: mediaType }));
const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** The app's tools, as pi's custom tools: a call waits for the app's result. */
class AppTools {
  private readonly calls = new Map<
    string,
    { done: (content: Content[]) => void; failed: (error: Error) => void; progress: (text: string) => void }
  >();

  constructor(private readonly send: (message: FromHelper) => void) {}

  define(tool: AppTool): ToolDefinition {
    return {
      name: tool.name,
      label: tool.name,
      description: tool.description,
      parameters: tool.inputSchema as ToolDefinition["parameters"],
      exposure: tool.searched ? "deferred" : "direct",
      // One after the other: what one changes, the next in the same reply may build on.
      executionMode: "sequential",
      execute: async (id, args, signal, onUpdate) => {
        const { promise, resolve, reject } = Promise.withResolvers<Content[]>();
        const cancel = () => {
          this.send({ type: "tool_cancel", id });
          reject(new Error("Stopped"));
        };
        this.calls.set(id, {
          done: resolve,
          failed: reject,
          progress: (text) => onUpdate?.({ content: [{ type: "text", text }], details: undefined }),
        });
        this.send({ type: "tool_call", id, name: tool.name, args });
        signal?.addEventListener("abort", cancel, { once: true });
        if (signal?.aborted) cancel();
        try {
          return { content: blocks(await promise), details: undefined };
        } finally {
          signal?.removeEventListener("abort", cancel);
          this.calls.delete(id);
        }
      },
    };
  }

  progress(id: string, text: string) {
    this.calls.get(id)?.progress(text);
  }

  result(id: string, content: Content[], isError: boolean) {
    const call = this.calls.get(id);
    if (!isError) return call?.done(content);
    call?.failed(new Error(content.map((block) => (block.type === "text" ? block.text : "")).join("\n") || "Failed"));
  }
}

/** The messages steered into the turn, until pi takes each in. */
class Steers {
  /** With pi, in the order pi takes them. */
  private queued: { id: string; text: string; images?: Image[] }[] = [];
  /** pi queues a message after an await, so they go one after the other. */
  private line: Promise<unknown>;
  private closed = false;

  constructor(
    private readonly session: AgentSession,
    private readonly send: (message: FromHelper) => void,
    started: Promise<unknown>,
  ) {
    this.line = started;
  }

  add(id: string, text: string, images?: Image[]) {
    this.line = this.line.then(() => this.queue({ id, text, images }));
  }

  recall(id: string) {
    this.line = this.line.then(async () => {
      if (this.closed || !this.queued.some((steer) => steer.id === id)) return;
      // pi only gives all of them back; the others go in again.
      this.session.clearQueue();
      const others = this.queued.filter((steer) => steer.id !== id);
      this.queued = [];
      this.send({ type: "steered", id, taken: false });
      for (const steer of others) await this.queue(steer);
    });
  }

  /** pi took the next one in. */
  taken() {
    const steer = this.queued.shift();
    if (steer) this.send({ type: "steered", id: steer.id, taken: true });
  }

  /** The turn is over: the app keeps what wasn't taken, and sends it again. */
  close() {
    this.closed = true;
    this.session.clearQueue();
  }

  private async queue(steer: { id: string; text: string; images?: Image[] }) {
    if (this.closed) return;
    this.queued.push(steer);
    try {
      await this.session.steer(steer.text, images(steer.images));
    } catch {
      // Refused: the app sends it as the next turn's message.
      this.queued = this.queued.filter((queued) => queued !== steer);
      if (!this.closed) this.send({ type: "steered", id: steer.id, taken: false });
    }
  }
}

async function open(open: Open, credentials: AppCredentials, tools: AppTools, send: (message: FromHelper) => void) {
  if (open.token) credentials.give(open.token);
  const modelRuntime = await runtime(credentials);
  const claude = open.model?.startsWith(`${CLAUDE}/`);
  const extensionFactories: ExtensionFactory[] = claude
    ? [(await import("@earendil-works/pi-claude-code/src/index.ts")).default as ExtensionFactory]
    : [];
  const search = open.tools.some((tool) => tool.searched);
  if (search) extensionFactories.push(createToolSearchExtension());
  const services = await createAgentSessionServices({
    cwd: open.cwd,
    agentDir: open.agentDir,
    modelRuntime,
    // The tools are chosen here and not in the session's `tools`: with that, pi neither registers the ones to
    // search for nor takes up the ones an earlier turn found.
    settingsManager: SettingsManager.inMemory({
      steeringMode: "all",
      defaultTools: search ? [...TOOLS, SEARCH] : TOOLS,
    }),
    // A repo's own `.pi` is never loaded.
    resourceLoaderOptions: {
      extensionFactories,
      noExtensions: true,
      // pi's own places for them; ours are the agents' shared ones.
      noSkills: true,
      additionalSkillPaths: skillFolders(open.cwd),
      agentsFilesOverride: ({ agentsFiles }) => ({ agentsFiles: withImports(agentsFiles) }),
      noPromptTemplates: true,
      noThemes: true,
      systemPrompt: open.systemPrompt,
      appendSystemPrompt: [],
    },
  });
  const models = offered(modelRuntime);
  const id = open.model ?? models[0]?.id;
  const slash = id?.indexOf("/") ?? -1;
  const model = id && modelRuntime.getModel(id.slice(0, slash), id.slice(slash + 1));
  if (!model) throw new Error(id ? `Hub has no model ${id}` : NO_MODEL);
  const sessionManager = SessionManager.inMemory(open.cwd, { id: open.sessionId }, open.entries);
  onEntry(sessionManager, (entry) => send({ type: "entry", format: CURRENT_SESSION_VERSION, entry }));
  const { session } = await createAgentSessionFromServices({
    services,
    sessionManager,
    model,
    thinkingLevel: open.effort,
    customTools: open.tools.map((tool) => tools.define(tool)),
  });
  // A conversation from before there was something to search for goes on with the tools it had.
  if (search) session.setActiveToolsByName([...session.getActiveToolNames(), SEARCH]);
  send({
    type: "ready",
    sessionId: sessionManager.getSessionId(),
    model: id,
    effort: session.supportsThinking() ? session.thinkingLevel : undefined,
    models,
  });
  return session;
}

/** Passes on what pi says as the turn runs. */
function report(session: AgentSession, steers: () => Steers, send: (message: FromHelper) => void) {
  let prompted = false;
  return (event: AgentSessionEvent) => {
    switch (event.type) {
      case "message_start":
        // The first is the prompt; each one after it was steered in.
        if (event.message.role !== "user") break;
        if (prompted) steers().taken();
        prompted = true;
        break;
      case "message_update": {
        const update = event.assistantMessageEvent;
        if (update.type === "text_start") send({ type: "text_start" });
        else if (update.type === "text_delta") send({ type: "text", delta: update.delta });
        else if (update.type === "thinking_start") send({ type: "thinking_start" });
        else if (update.type === "thinking_delta") send({ type: "thinking", delta: update.delta });
        break;
      }
      case "message_end": {
        if (event.message.role !== "assistant") break;
        const { usage } = event.message;
        const context = session.getContextUsage();
        send({
          type: "usage",
          tokens: usage.totalTokens,
          costUsd: usage.cost.total,
          context: context?.tokens ? { used: context.tokens, max: context.contextWindow } : undefined,
        });
        break;
      }
      case "tool_execution_start":
        send({ type: "tool_start", id: event.toolCallId, name: event.toolName, args: event.args });
        break;
      case "tool_execution_end": {
        const content = (event.result?.content ?? []) as { type: string; text?: string }[];
        const output = content.map((block) => (block.type === "text" ? block.text : `[${block.type}]`)).join("\n");
        send({ type: "tool_end", id: event.toolCallId, output, isError: event.isError });
        break;
      }
      case "compaction_end":
        if (event.result) {
          const { tokensBefore, estimatedTokensAfter } = event.result;
          send({ type: "compacted", tokensBefore, tokensAfter: estimatedTokensAfter });
        }
        break;
    }
  };
}

/** Why the turn failed, when its last reply says it did. */
function failure(session: AgentSession): string | undefined {
  const last = session.messages.findLast((message) => message.role === "assistant") as AssistantMessage | undefined;
  if (last?.stopReason === "error") return last.errorMessage ?? "The model failed without saying why";
  if (last?.stopReason === "aborted") return "Stopped";
}

/** Runs the turn the app asks for on stdin. */
export async function run(): Promise<void> {
  registerBunOAuthFlows();
  let settled = false;
  // Nothing follows `settled`: the app has let go of this process by then.
  const send = (message: FromHelper) => {
    if (settled) return;
    settled = message.type === "settled";
    process.stdout.write(`${JSON.stringify(message)}\n`);
  };
  const credentials = new AppCredentials((provider) => send({ type: "token_needed", provider }));
  const tools = new AppTools(send);
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });

  let session: AgentSession | undefined;
  let steers: Steers | undefined;
  let aborted = false;
  const opened = Promise.withResolvers<Open>();
  const prompted = Promise.withResolvers<Extract<FromApp, { type: "prompt" }>>();
  const ended = Promise.withResolvers<"ended">();
  // Steers that come before the session is open.
  const early: (() => void)[] = [];
  const steering = (act: () => void) => (steers ? act() : early.push(act));

  lines.on("line", (line) => {
    const message = JSON.parse(line) as FromApp;
    switch (message.type) {
      case "open":
        return opened.resolve(message);
      case "prompt":
        return prompted.resolve(message);
      case "steer":
        return steering(() => steers!.add(message.id, message.text, message.images));
      case "recall":
        return steering(() => steers!.recall(message.id));
      case "tool_progress":
        return tools.progress(message.id, message.text);
      case "tool_result":
        return tools.result(message.id, message.content, message.isError ?? false);
      case "token":
        return credentials.give(message.token);
      case "abort":
        aborted = true;
        void session?.abort();
    }
  });
  // The app closes the input to end the session: a turn still running stops.
  lines.on("close", () => {
    ended.resolve("ended");
    void session?.abort();
  });

  const turn = async () => {
    const first = await Promise.race([opened.promise, ended.promise]);
    if (first === "ended") return;
    prepare(process.env, first.agentDir);
    session = await open(first, credentials, tools, send);
    const prompt = await Promise.race([prompted.promise, ended.promise]);
    if (prompt === "ended") return;
    if (aborted) throw new Error("Stopped");
    const started = Promise.withResolvers<void>();
    steers = new Steers(session, send, started.promise);
    for (const act of early.splice(0)) act();
    session.subscribe(report(session, () => steers!, send));
    await session.prompt(prompt.text, {
      images: images(prompt.images),
      expandPromptTemplates: false,
      preflightResult: () => started.resolve(),
    });
    send({ type: "settled", error: failure(session) });
  };

  try {
    await turn();
  } catch (error) {
    send({ type: "settled", error: message(error) });
  }
  steers?.close();
  if (session?.model?.provider === CLAUDE) {
    // Awaited before the session goes, or the turn's folder in /tmp stays behind.
    const { closeClaudeProcesses } = await import("@earendil-works/pi-claude-code/src/claude-cli.ts");
    await closeClaudeProcesses();
  }
  session?.dispose();
  lines.close();
  await new Promise<void>((resolve) => process.stdout.write("", () => resolve()));
}
