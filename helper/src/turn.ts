// One turn: opens the conversation from the app's stored entries, runs the
// prompt until pi settles, and exits. Nothing is kept on disk.
import { createInterface } from "node:readline";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type AssistantMessage, getSupportedThinkingLevels } from "@earendil-works/pi-ai";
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
import { BACKGROUND, bash, RUN } from "./bash.ts";
import { botSection, Handoff } from "./bot.ts";
import * as claudePlan from "./claude.ts";
import {
  accountId,
  BACKEND,
  fromEvent,
  fromHeaders,
  fromRefusal,
  guard,
  HELD,
  PROVIDER as CHATGPT,
  redirect,
  redirectFetch,
  searcher,
  standIn,
} from "./chatgpt.ts";
import { AppCredentials } from "./credentials.ts";
import { prepare } from "./environment.ts";
import { FAKE_MODEL, fakeProvider } from "./fake.ts";
import { instructions, skillFolders, withSkill } from "./instructions.ts";
import { passing } from "./passing.ts";
import type { AppTool, Content, FromApp, FromHelper, Image, Limits, ModelInfo, Open } from "./protocol.ts";
import { type Search, webTools } from "./web.ts";

/** pi's own tools, always in this order: the provider's cache depends on it. */
const TOOLS = ["read", "write", "edit", "grep", "find", "ls", "bash"];
/** Those of them a session that only reads goes without. */
const EDITING = ["write", "edit"];
const SEARCH = "tool_search";
const CLAUDE = claudePlan.PROVIDER;
const NO_MODEL = "Hub has no model to run on yet";
/** How much room pi keeps free by default: it compacts a context that leaves less. */
const RESERVE = 16_384;

export async function runtime(credentials: AppCredentials) {
  const runtime = await ModelRuntime.create({ credentials, modelsPath: null, allowModelNetwork: false });
  if (process.env[FAKE_MODEL]) runtime.registerNativeProvider(fakeProvider());
  return runtime;
}

/** `gpt-6.2-sol` as `[6.2, "sol"]`. */
function version(id: string): [number, string] {
  const [, number, name] = /^gpt-([\d.]+)-(\w+)$/.exec(id) ?? [];
  return [Number(number ?? 0), name ?? ""];
}

/** The newest Sol first, which a thread runs on when none is picked; then the rest, newest first. */
function order(a: { id: string }, b: { id: string }) {
  const [left, right] = [version(a.id), version(b.id)];
  const sol = (name: string) => (name === "sol" ? 1 : 0);
  return sol(right[1]) - sol(left[1]) || right[0] - left[0] || left[1].localeCompare(right[1]);
}

/** The models a turn can run on now. The plans' own come with their sign-ins. */
export function offered(runtime: ModelRuntime, chatgpt: boolean, claude: ModelInfo[] = []): ModelInfo[] {
  const plan = chatgpt ? [...runtime.getModels(CHATGPT)].sort(order) : [];
  const own = [...runtime.getModels("fake"), ...plan].map((model) => ({
    id: `${model.provider}/${model.id}`,
    name: model.name,
    efforts: getSupportedThinkingLevels(model).filter((level) => level !== "off" && level !== "minimal"),
  }));
  return [...own, ...claude];
}

/** What a turn could run on now, for `--models`: of the plans named, those signed in. */
export async function models(chatgpt: boolean, claude: boolean): Promise<ModelInfo[]> {
  prepare(process.env, tmpdir());
  const found = claude ? await claudePlan.listed() : [];
  return offered(await runtime(new AppCredentials(() => {})), chatgpt, found);
}

/**
 * Follows the ChatGPT requests of a turn: a token the backend refuses is
 * replaced once by the app's, and a refusal for the plan's limit is told.
 */
function watchRequests(credentials: AppCredentials, limits: (limits: Limits | undefined) => void) {
  const inner = globalThis.fetch;
  const codex = redirect(`${BACKEND}/codex/`);
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = typeof input === "string" || input instanceof URL ? redirect(String(input)) : input;
    if (typeof url !== "string" || !url.startsWith(codex)) return inner(url, init);
    let response = await inner(url, init);
    if (response.status === 401) {
      const headers = new Headers(init?.headers);
      const refused = headers.get("authorization")?.replace(/^Bearer /, "") ?? "";
      const access = await credentials.renewed(CHATGPT, refused);
      if (access && access !== refused) {
        headers.set("authorization", `Bearer ${access}`);
        headers.set("chatgpt-account-id", accountId(access) ?? "");
        response = await inner(url, { ...init, headers });
      }
    }
    if (response.status === 429) {
      const headers: Record<string, string> = {};
      response.headers.forEach((value, name) => (headers[name] = value));
      limits(fromRefusal(await response.clone().text(), headers));
    }
    return response;
  }) as typeof fetch;
}

/** What ChatGPT's answers say about the plan's limits: its headers over HTTP, its events over a websocket. */
const limitReports =
  (limits: (limits: Limits | undefined) => void): ExtensionFactory =>
  (pi) => {
    pi.on("after_provider_response", (event) => {
      if (event.status < 400) limits(fromHeaders(event.headers));
    });
    pi.on("provider_stream_event", (event) => {
      if (event.provider === CHATGPT) limits(fromEvent(event.data));
    });
  };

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

/** The user's `text` as the model gets it: a skill picked by its name is asked for. */
const asked = (session: AgentSession, text: string) => withSkill(text, session.resourceLoader.getSkills().skills);

/**
 * The app gives only what the last compaction keeps of a long conversation,
 * without its start. pi reads which tools a conversation has from its system
 * messages, so the compaction's copy of them goes in as the new first entry.
 */
function rooted(entries: SessionEntry[]): SessionEntry[] {
  const [first] = entries;
  if (!first?.parentId) return entries;
  const compaction = entries.findLast((entry) => entry.type === "compaction");
  if (!compaction?.systemMessage) return entries;
  // Not an id pi makes: it's never stored.
  const id = "root";
  const { timestamp, systemMessage } = compaction;
  const root: SessionEntry = { type: "message", id, parentId: null, timestamp, message: systemMessage };
  return [root, { ...first, parentId: id }, ...entries.slice(1)];
}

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
      execute: (id, args, signal, onUpdate) => this.run(tool.name, id, args, signal, onUpdate),
    };
  }

  /** Asks the app to run its tool `name`, and waits for what it says. */
  async run(
    name: string,
    id: string,
    args: unknown,
    signal?: AbortSignal,
    onUpdate?: Parameters<ToolDefinition["execute"]>[3],
  ) {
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
    this.send({ type: "tool_call", id, name, args });
    signal?.addEventListener("abort", cancel, { once: true });
    if (signal?.aborted) cancel();
    try {
      return { content: blocks(await promise), details: undefined };
    } finally {
      signal?.removeEventListener("abort", cancel);
      this.calls.delete(id);
    }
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
      await this.session.steer(asked(this.session, steer.text), images(steer.images));
    } catch {
      // Refused: the app sends it as the next turn's message.
      this.queued = this.queued.filter((queued) => queued !== steer);
      if (!this.closed) this.send({ type: "steered", id: steer.id, taken: false });
    }
  }
}

/** Opens the turn's session, and for a bot's thread the handoff that goes with it. */
async function open(open: Open, credentials: AppCredentials, tools: AppTools, send: (message: FromHelper) => void) {
  if (open.token) credentials.give(open.token);
  const modelRuntime = await runtime(credentials);
  let claudeModels: ModelInfo[] = [];
  if (open.claude) {
    // The settings' command, never one of the user's shell.
    process.env.PI_CLAUDE_CODE_COMMAND = open.claude.command;
    const kept = open.claude.models as Parameters<typeof claudePlan.models>[0];
    claudeModels = claudePlan.models(open.claude.discover ? await claudePlan.discover() : kept);
  }
  const models = offered(modelRuntime, open.token?.provider === CHATGPT, claudeModels);
  const id = open.model ?? models[0]?.id;
  const claude = id?.startsWith(`${CLAUDE}/`);
  if (claude && !open.claude) throw new Error("Claude Code isn't installed");
  let handoff: Handoff | undefined;
  let claudeSearch: Search | undefined;
  if (claude) {
    const plan = claudePlan.hooks((limits, charged) => {
      if (handoff && (limits?.limited || charged)) handoff.limited = true;
      send({ type: "limits", provider: CLAUDE, limits, charged });
    });
    (globalThis as { hubClaude?: unknown }).hubClaude = plan;
    const folder = join(open.agentDir, "search");
    claudeSearch = claudePlan.searcher({ command: open.claude!.command, folder, plan });
  }
  const extensionFactories: ExtensionFactory[] = claude
    ? [(await import("@earendil-works/pi-claude-code/src/index.ts")).default as ExtensionFactory]
    : [];
  const search = open.tools.some((tool) => tool.searched);
  if (search) extensionFactories.push(createToolSearchExtension());
  const chatgpt = guard(open.usedUp);
  // Every request to a model goes through here, a turn's and a summary's, over HTTP or a websocket.
  const stream = modelRuntime.streamSimple.bind(modelRuntime);
  modelRuntime.streamSimple = (model, context, options) => {
    const held = model.provider === CHATGPT ? chatgpt.held() : undefined;
    if (!held) return stream(model, context, options);
    send({ type: "limits", limits: held });
    throw new Error(HELD);
  };
  const limits = (limits: Limits | undefined) => {
    if (!limits) return;
    if (handoff && limits.limited) handoff.limited = true;
    chatgpt.note(limits);
    send({ type: "limits", limits });
  };
  extensionFactories.push(limitReports(limits));
  if (open.bot) extensionFactories.push(botSection(open.bot.prompt));
  watchRequests(credentials, limits);
  const slash = id?.indexOf("/") ?? -1;
  const own = open.readOnly ? TOOLS.filter((tool) => !EDITING.includes(tool)) : TOOLS;
  let webSearch = claudeSearch;

  /** A session on `sessionManager`'s conversation: the turn's, or one beside it that writes a bot's handoff. */
  const start = async (sessionManager: SessionManager, handingOver?: Handoff, compacts = true) => {
    const settingsManager = SettingsManager.inMemory({
      steeringMode: "all",
      // The tools are chosen here and not in the session's `tools`: with that, pi neither registers the ones to
      // search for nor takes up the ones an earlier turn found.
      defaultTools: search ? [...own, SEARCH] : own,
      ...(compacts ? {} : { compaction: { enabled: false } }),
    });
    const services = await createAgentSessionServices({
      cwd: open.cwd,
      agentDir: open.agentDir,
      modelRuntime,
      settingsManager,
      // A repo's own `.pi` is never loaded.
      resourceLoaderOptions: {
        extensionFactories: handingOver ? [...extensionFactories, handingOver.extension] : extensionFactories,
        noExtensions: true,
        // pi's own places for them; ours are the agents' shared ones.
        noSkills: true,
        additionalSkillPaths: skillFolders(open.cwd),
        agentsFilesOverride: ({ agentsFiles }) => ({
          agentsFiles: instructions(open.cwd, agentsFiles, !!open.bot),
        }),
        noPromptTemplates: true,
        noThemes: true,
        systemPrompt: open.systemPrompt,
        appendSystemPrompt: [],
      },
    });
    const model = id && modelRuntime.getModel(id.slice(0, slash), id.slice(slash + 1));
    if (!model) throw new Error(id ? `Hub has no model ${id}` : NO_MODEL);
    if (model.provider === CHATGPT && !open.token) throw new Error("Hub isn't signed in to ChatGPT");
    const at = standIn();
    const reached = at && model.provider === CHATGPT ? { ...model, baseUrl: `${at}/backend-api` } : model;
    if (open.bot && compacts) {
      // pi compacts what leaves less than the reserve free; a bot hands over at its threshold.
      const reserveTokens = Math.max(RESERVE, model.contextWindow - open.bot.handoff.threshold);
      settingsManager.applyOverrides({ compaction: { reserveTokens } });
    }
    if (model.provider === CHATGPT && !webSearch) {
      const access = async () => {
        const credential = await credentials.modify(CHATGPT);
        return credential?.type === "oauth" ? credential.access : undefined;
      };
      webSearch = searcher({ model: model.id, sessionId: sessionManager.getSessionId(), access, plan: chatgpt });
    }
    let replies = 0;
    const inApp = {
      run: ((id, args, signal, onUpdate) => tools.run(RUN, id, args, signal, onUpdate)) as ToolDefinition["execute"],
      reply: () => replies,
    };
    const { session } = await createAgentSessionFromServices({
      services,
      sessionManager,
      model: reached,
      thinkingLevel: open.effort,
      customTools: [
        bash(open.cwd, (id, args, signal) => tools.run(BACKGROUND, id, args, signal), open.bot && inApp),
        ...webTools(webSearch),
        ...open.tools.map((tool) => tools.define(tool)),
      ],
    });
    session.subscribe((event) => {
      if (event.type === "message_start" && event.message.role === "assistant") replies++;
    });
    // A conversation from before there was something to search for goes on with the tools it had.
    if (search) session.setActiveToolsByName([...session.getActiveToolNames(), SEARCH]);
    return session;
  };

  const sessionManager = SessionManager.inMemory(open.cwd, { id: open.sessionId }, rooted(open.entries));
  onEntry(sessionManager, (entry) => send({ type: "entry", format: CURRENT_SESSION_VERSION, entry }));
  if (open.bot) {
    const { request } = open.bot.handoff;
    handoff = new Handoff(send, async (entries, signal) => {
      // The same conversation, under the same id, so the provider has it cached.
      const copy = SessionManager.inMemory(open.cwd, { id: sessionManager.getSessionId() }, [...entries]);
      return reply(await start(copy, undefined, false), request, signal, send);
    });
  }
  const session = await start(sessionManager, handoff);
  if (handoff) handoff.session = session;
  send({
    type: "ready",
    sessionId: sessionManager.getSessionId(),
    model: id,
    effort: session.supportsThinking() ? session.thinkingLevel : undefined,
    models,
  });
  return { session, handoff };
}

/** What `session` replies to `request`, if it does; its use of the plan is told, and nothing else of it. */
async function reply(session: AgentSession, request: string, signal: AbortSignal, send: (message: FromHelper) => void) {
  const stop = () => void session.abort();
  signal.addEventListener("abort", stop, { once: true });
  session.subscribe((event) => {
    if (event.type !== "message_end" || event.message.role !== "assistant") return;
    const { usage } = event.message;
    send({ type: "usage", tokens: usage.totalTokens, costUsd: usage.cost.total });
  });
  try {
    if (signal.aborted) return;
    await session.prompt(request, { expandPromptTemplates: false });
    if (failure(session)) return;
    const last = session.messages.findLast((message) => message.role === "assistant") as AssistantMessage | undefined;
    const text = last?.content.map((block) => (block.type === "text" ? block.text : "")).join("");
    return text?.trim() || undefined;
  } catch (error) {
    console.error(`The bot couldn't write its handoff: ${message(error)}`);
  } finally {
    signal.removeEventListener("abort", stop);
    session.dispose();
  }
}

/** Passes on what pi says as the turn runs. */
function report(session: AgentSession, steers: () => Steers, send: (message: FromHelper) => void, bot: boolean) {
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
      case "auto_retry_start":
        // The request failed, maybe partway through the reply, and is sent again.
        send({ type: "dropped" });
        break;
      case "compaction_end":
        // As is one that had no room for its reply.
        if (event.willRetry) send({ type: "dropped" });
        // A bot's own thread shows nothing of it.
        if (event.result && !bot) {
          const { tokensBefore, estimatedTokensAfter } = event.result;
          send({ type: "compacted", tokensBefore, tokensAfter: estimatedTokensAfter });
        }
        break;
    }
  };
}

/**
 * Compacts a bot's conversation before the turn's message, as it has run long
 * enough. With nothing to compact, only its part of the prompt is renewed.
 */
async function startOver(session: AgentSession, handoff: Handoff) {
  try {
    await session.compact();
  } catch (error) {
    // Stopped or put off, it waits for a later turn; else the handoff is done and the turn goes on.
    if (!handoff.asked && /nothing to compact|already compacted/i.test(message(error))) await handoff.refresh();
  }
}

/** Why the turn failed, when its last reply says it did. */
function failure(session: AgentSession): string | undefined {
  const last = session.messages.findLast((message) => message.role === "assistant") as AssistantMessage | undefined;
  if (last?.stopReason === "error") return last.errorMessage ?? "The model failed without saying why";
  if (last?.stopReason === "aborted") return "Stopped";
}

const settledWith = (error?: string): FromHelper => ({ type: "settled", error, passing: error ? passing(error) : undefined });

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
  const credentials = new AppCredentials((provider, refused) => send({ type: "token_needed", provider, refused }));
  redirectFetch();
  const tools = new AppTools(send);
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });

  let session: AgentSession | undefined;
  let handoff: Handoff | undefined;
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
      case "token_failed":
        return credentials.fail(message.provider, message.error);
      case "handoff_done":
        return handoff?.done(message);
      case "abort":
        aborted = true;
        void session?.abort();
    }
  });
  // The app closes the input to end the session: a turn still running stops.
  lines.on("close", () => {
    ended.resolve("ended");
    handoff?.ended();
    void session?.abort();
  });

  const turn = async () => {
    const first = await Promise.race([opened.promise, ended.promise]);
    if (first === "ended") return;
    prepare(process.env, first.agentDir);
    ({ session, handoff } = await open(first, credentials, tools, send));
    const prompt = await Promise.race([prompted.promise, ended.promise]);
    if (prompt === "ended") return;
    if (aborted) throw new Error("Stopped");
    const started = Promise.withResolvers<void>();
    steers = new Steers(session, send, started.promise);
    for (const act of early.splice(0)) act();
    session.subscribe(report(session, () => steers!, send, !!handoff));
    if (handoff && first.bot!.handoff.due) await startOver(session, handoff);
    if (aborted) throw new Error("Stopped");
    await session.prompt(asked(session, prompt.text), {
      images: images(prompt.images),
      expandPromptTemplates: false,
      preflightResult: () => started.resolve(),
    });
    send(settledWith(failure(session)));
  };

  try {
    await turn();
  } catch (error) {
    send(settledWith(message(error)));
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
