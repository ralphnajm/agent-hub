// A bot's own thread: the part of the prompt about itself, and the handoff it
// writes when its conversation is compacted. The tests are the app.
import { expect, test } from "bun:test";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { SessionEntry } from "@earendil-works/pi-coding-agent";
import type { Bot, Open } from "../src/protocol.ts";
import { folder, open, Turn } from "./helper.ts";

type Message = { role: string; content: unknown; timestamp?: number; [key: string]: unknown };
type Request = { model: string; messages: Message[] };

/** What the fake model does when asked to hand over: writes to its memory, then says what it did. */
const REQUEST = "Hand over: first `echo saved >> saved.txt`";
const FILLER = "filler ".repeat(6000);
/** A command with a long output: about 12,000 tokens of it. */
const LOUD = "run `head -c 48000 /dev/zero | tr '\\0' x`";
const TOOL = { name: "mcp__agent-hub__task_get", description: "Reads.", inputSchema: { type: "object" } };

interface Ask {
  /** The context past which it hands over; far off by default. */
  threshold?: number;
  due?: boolean;
  request?: string;
  /** The part of the prompt the app has now. */
  prompt?: string;
  model?: string;
  tools?: Open["tools"];
  /** Called while the app's answer to a handoff is awaited. */
  during?: (turn: Turn) => void;
  /** More of what the turn opens with, and of its environment. */
  open?: Partial<Open>;
  env?: Record<string, string>;
}

class Talk {
  readonly entries: SessionEntry[] = [];
  private sessionId?: string;
  private readonly log: string;

  constructor(readonly cwd: string) {
    this.log = join(cwd, "requests.jsonl");
  }

  requests(): Request[] {
    if (!existsSync(this.log)) return [];
    return readFileSync(this.log, "utf8").trim().split("\n").map((line) => JSON.parse(line));
  }

  /** A turn on `text`, answering each handoff as the app does. `given` is what of the conversation it's given. */
  async ask(text: string, how: Ask = {}, given: SessionEntry[] = this.entries) {
    const turn = this.start(text, how, given);
    let answered = 0;
    while (!turn.said.some((said) => said.type === "settled")) {
      const asks = turn.all("handoff");
      if (asks.length > answered) {
        const { text } = asks[answered++]!;
        how.during?.(turn);
        const summary = text && `Handoff: ${text}`;
        turn.send({ type: "handoff_done", prompt: how.prompt ?? "You are Keeper.", summary });
      }
      await Bun.sleep(10);
    }
    await turn.ended();
    this.sessionId = (await turn.until("ready")).sessionId;
    this.entries.push(...turn.all("entry").map(({ entry }) => entry));
    return turn;
  }

  start(text: string, how: Ask = {}, given: SessionEntry[] = this.entries) {
    const { threshold = 150_000, due, request = REQUEST, prompt = "You are Keeper.", model, tools = [] } = how;
    const bot: Bot = { prompt, handoff: { request, threshold, due } };
    const turn = new Turn(this.cwd, { AGENT_HUB_PI_FAKE_LOG: this.log, ...how.env });
    turn.runsCommands = true;
    turn.send(open(this.cwd, { bot, model, tools, entries: given, sessionId: this.sessionId, ...how.open }));
    turn.send({ type: "prompt", text });
    return turn;
  }

  /** Enough turns that there's something older than what pi keeps as it is. */
  async long(how: Ask = {}) {
    for (const part of ["first", "second", "third"]) await this.ask(`${part}, take your time ${FILLER}`, how);
  }

  saved() {
    const file = join(this.cwd, "saved.txt");
    return existsSync(file) ? readFileSync(file, "utf8").trim().split("\n").length : 0;
  }
}

const text = (message: Message) =>
  typeof message.content === "string"
    ? message.content
    : (message.content as { text?: string }[]).map((block) => block.text ?? "").join("");
const said = (request: Request) => request.messages.filter((message) => message.role !== "system").map(text);
const bare = (messages: Message[]) => messages.map(({ timestamp, ...message }) => message);
const compactions = (entries: SessionEntry[]) => entries.filter((entry) => entry.type === "compaction");

test("a bot keeps the part about itself it first got", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.ask("one", { prompt: "Memory: nothing yet." });
  // Its memory changed meanwhile: what was sent is sent again as it was, and nothing about it.
  await talk.ask("two", { prompt: "Memory: the index." });
  const [first, second] = talk.requests();
  expect(second!.messages.slice(0, first!.messages.length)).toEqual(first!.messages);
  expect(second!.messages.slice(first!.messages.length).map((message) => message.role)).toEqual(["assistant", "user"]);
  expect(JSON.stringify(first)).toContain("Memory: nothing yet.");
  expect(JSON.stringify(second)).not.toContain("Memory: the index.");
});

test("it hands over in the middle of a turn, unseen, and gets today's part", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  const old = { prompt: "Memory: nothing yet." };
  await talk.long(old);
  const before = talk.requests().length;
  const turn = await talk.ask(LOUD, { threshold: 40_000, prompt: "Memory: the index." });

  expect(turn.all("handoff")).toEqual([{ type: "handoff", text: expect.stringContaining("Done:") }]);
  expect(talk.saved()).toBe(1);
  const requests = talk.requests().slice(before);
  // The turn's request, the handoff's two beside it, and the turn's next.
  expect(requests).toHaveLength(4);
  const [asked, handing, , after] = requests;
  // The same request, and more: what the provider has cached covers it.
  expect(bare(handing!.messages.slice(0, asked!.messages.length))).toEqual(bare(asked!.messages));
  expect(said(handing!).at(-1)).toBe(REQUEST);
  // After it: today's part, the handoff, then what was recent.
  expect(JSON.stringify(after)).toContain("Memory: the index.");
  expect(JSON.stringify(after)).not.toContain("Memory: nothing yet.");
  expect(said(after!)[0]).toContain("Handoff: Done:");
  expect(said(after!).some((one) => one.startsWith("first, "))).toBe(false);
  expect(said(after!).at(-1)).toContain("xxxx");
  expect(JSON.stringify(after)).not.toContain("Hand over:");

  // Nothing of it is told or stored, and the turn ends as any.
  expect(turn.all("compacted")).toEqual([]);
  expect(turn.all("tool_start")).toHaveLength(1);
  expect(turn.text()).not.toContain("saved");
  expect(turn.text()).toContain("Done:");
  expect(compactions(talk.entries)).toHaveLength(1);
  expect(JSON.stringify(talk.entries)).not.toContain("Hand over:");
  // Its own use is counted, without its context.
  expect(turn.all("usage").filter((usage) => !usage.context).length).toBeGreaterThanOrEqual(2);

  // The next turn goes on from there, also given only what the compaction keeps.
  await talk.ask("and then", { prompt: "Memory: later still." });
  const next = talk.requests().at(-1)!;
  expect(bare(next.messages.slice(0, after!.messages.length))).toEqual(bare(after!.messages));
  const compaction = compactions(talk.entries)[0]! as Extract<SessionEntry, { type: "compaction" }>;
  const cut = talk.entries.slice(talk.entries.findIndex((entry) => entry.id === compaction.firstKeptEntryId));
  await talk.ask("and again", {}, cut);
  const short = talk.requests().at(-1)!;
  expect(JSON.stringify(short)).toContain("Memory: the index.");
  expect(JSON.stringify(short)).not.toContain("Memory: nothing yet.");
  expect(bare(short.messages.slice(0, after!.messages.length))).toEqual(bare(after!.messages));
}, 120_000);

test("between turns it hands over before the message", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long();
  const turn = await talk.ask("go on", { threshold: 25_000, prompt: "Memory: new." });
  expect(turn.all("handoff")).toHaveLength(1);
  const last = talk.requests().at(-1)!;
  expect(said(last)[0]).toContain("Handoff: Done:");
  expect(said(last).at(-1)).toBe("go on");
  expect(JSON.stringify(last)).toContain("Memory: new.");
}, 120_000);

test("after long enough it hands over however small it is", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long();
  const turn = await talk.ask("go on", { due: true, prompt: "Memory: new." });
  expect(turn.all("handoff")).toEqual([{ type: "handoff", text: expect.stringContaining("Done:") }]);
  expect(turn.all("compacted")).toEqual([]);
  expect(said(talk.requests().at(-1)!)[0]).toContain("Handoff: Done:");
  expect(JSON.stringify(talk.requests().at(-1))).toContain("Memory: new.");
}, 120_000);

test("with nothing to compact, only its part is renewed", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.ask("one", { prompt: "Memory: old." });
  const turn = await talk.ask("two", { due: true, prompt: "Memory: new." });
  expect(turn.all("handoff")).toEqual([{ type: "handoff" }]);
  expect(turn.text()).toBe("OK: two");
  expect(talk.saved()).toBe(0);
  expect(compactions(talk.entries)).toEqual([]);
  const last = talk.requests().at(-1)!;
  expect(last.messages.findLast((message) => message.role === "system")).toBeDefined();
  expect(JSON.stringify(last)).toContain("Memory: new.");
  // And it stays.
  await talk.ask("three", { prompt: "Memory: newer." });
  expect(JSON.stringify(talk.requests().at(-1))).not.toContain("Memory: newer.");
});

test("when it can't write one, pi's summary stands, with today's part", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long({ prompt: "Memory: old." });
  const turn = await talk.ask("go on", { threshold: 25_000, request: "Hand over, and fail", prompt: "Memory: new." });
  expect(turn.all("handoff")).toEqual([{ type: "handoff" }]);
  expect(turn.text()).toBe("OK: go on");
  const last = talk.requests().at(-1)!;
  expect(said(last)[0]).toContain("Summary: it went well.");
  expect(JSON.stringify(last)).toContain("Memory: new.");
  expect(JSON.stringify(last)).not.toContain("Memory: old.");
  expect(turn.all("compacted")).toEqual([]);
}, 120_000);

test("a conversation that overflowed is compacted without asking the bot", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long({ prompt: "Memory: old." });
  const turn = await talk.ask("overflow", { prompt: "Memory: new." });
  expect(turn.all("handoff")).toEqual([{ type: "handoff" }]);
  expect(talk.saved()).toBe(0);
  expect(turn.text()).toBe("OK: overflow");
  expect(JSON.stringify(talk.requests().at(-1))).toContain("Memory: new.");
}, 120_000);

test("a stop while it writes ends the turn, and compacts nothing", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long({ tools: [TOOL] });
  const turn = talk.start("go on", { threshold: 25_000, request: "Hand over with the app tool", tools: [TOOL] });
  await turn.until("tool_call");
  turn.send({ type: "abort" });
  expect((await turn.until("settled")).error).toBe("Stopped");
  expect(turn.all("handoff")).toEqual([]);
  expect(compactions(turn.all("entry").map(({ entry }) => entry))).toEqual([]);
}, 120_000);

test("a message sent while it writes goes in after", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long();
  const during = (turn: Turn) => turn.send({ type: "steer", id: "m1", text: "and this" });
  const turn = await talk.ask(LOUD, { threshold: 40_000, during });
  expect(turn.all("steered")).toEqual([{ type: "steered", id: "m1", taken: true }]);
  const last = talk.requests().at(-1)!;
  expect(said(last).at(-1)).toBe("and this");
  expect(said(last)[0]).toContain("Handoff: Done:");
}, 120_000);

test("a used-up limit puts it off, and compacts nothing", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long();
  const refusal = readFileSync(join(import.meta.dir, "fixtures", "usage-limit.json"), "utf8");
  using server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response(refusal, { status: 429 }) });
  const payload = Buffer.from(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "account" } }));
  const access = `header.${payload.toString("base64url")}.signature`;
  const token = { provider: "openai-codex", access, expires: Date.now() + 3_600_000 };
  const env = { AGENT_HUB_PI_FAKE_MODEL: "", AGENT_HUB_CHATGPT_URL: `http://127.0.0.1:${server.port}` };
  const model = "openai-codex/gpt-6.2-sol";
  const turn = await talk.ask("go on", { threshold: 25_000, model, env, open: { token } });
  expect(turn.all("limits").some((said) => said.limits.limited)).toBe(true);
  expect(turn.all("settled")[0]!.error).toBeDefined();
  expect(turn.all("handoff")).toEqual([]);
  expect(compactions(talk.entries)).toEqual([]);
}, 120_000);

test("on Claude, it hands over beside a turn that waits on a tool", async () => {
  using dir = folder();
  const talk = new Talk(dir.path);
  await talk.long();
  const log = join(dir.path, "claude.jsonl");
  const env = { FAKE_CLAUDE_PLAN: "max", FAKE_CLAUDE_LOG: log };
  const command = join(import.meta.dir, "../../scripts/fake-claude.py");
  const claude = { command, models: [], discover: true };
  const how = { threshold: 90_000, model: "claude-code/claude-sonnet-5-5", env, open: { claude } };
  // The call comes with a context past the threshold, so it hands over once the command has run.
  const turn = await talk.ask(`heavy ${LOUD}`, how);
  expect(turn.all("settled")[0]!.error).toBeUndefined();
  expect(turn.all("handoff")).toEqual([{ type: "handoff", text: expect.stringContaining("Done: ") }]);
  expect(compactions(talk.entries)).toHaveLength(1);
  expect(turn.text()).toContain("xxxx");
  // Every claude it started is gone with the turn.
  const pids = readFileSync(log, "utf8").trim().split("\n").map((line) => JSON.parse(line).pid as number);
  for (const pid of pids) expect(() => process.kill(pid, 0)).toThrow();
}, 120_000);
