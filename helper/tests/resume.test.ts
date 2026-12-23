// What the model is sent when a conversation goes on in a new process, after a
// turn that ended and after one that was killed, from the entries alone.
import { expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { CURRENT_SESSION_VERSION, type SessionEntry } from "@earendil-works/pi-coding-agent";
import type { Open } from "../src/protocol.ts";
import { ask, folder, open, Turn } from "./helper.ts";

type Request = { model: string; messages: { role: string; content: unknown; [key: string]: unknown }[] };

/** A conversation as the app drives it: every entry stored, and given to the next turn. */
class Conversation {
  readonly entries: SessionEntry[] = [];
  private sessionId?: string;
  private readonly log: string;

  constructor(
    readonly cwd: string,
    private readonly env: Record<string, string> = {},
    private readonly tools: Open["tools"] = [],
  ) {
    this.log = join(cwd, "requests.jsonl");
  }

  requests(): Request[] {
    if (!existsSync(this.log)) return [];
    return readFileSync(this.log, "utf8").trim().split("\n").map((line) => JSON.parse(line));
  }

  async ask(text: string, model = "fake/echo") {
    const turn = await ask(this.cwd, text, this.open(model), { ...this.env, AGENT_HUB_PI_FAKE_LOG: this.log });
    await turn.ended();
    await this.keep(turn);
    return turn;
  }

  /** Kills the turn on `text` once `when` holds. */
  async cut(text: string, when: (turn: Turn) => Promise<unknown>, model = "fake/echo") {
    const turn = new Turn(this.cwd, { AGENT_HUB_PI_FAKE_LOG: this.log });
    turn.send(open(this.cwd, this.open(model)));
    turn.send({ type: "prompt", text });
    await when(turn);
    await turn.kill();
    await this.keep(turn);
  }

  /** Waits for the request that `which` picks. */
  async asked(which: (request: Request) => boolean) {
    while (!this.requests().some(which)) await Bun.sleep(20);
  }

  private open(model: string) {
    return { model, entries: this.entries, sessionId: this.sessionId, tools: this.tools };
  }

  private async keep(turn: Turn) {
    this.sessionId = (await turn.until("ready")).sessionId;
    for (const { format, entry } of turn.all("entry")) {
      expect(format).toBe(CURRENT_SESSION_VERSION);
      expect(entry.parentId).toBe(this.entries.at(-1)?.id ?? null);
      this.entries.push(entry);
    }
  }
}

const text = (message: Request["messages"][number]) =>
  typeof message.content === "string"
    ? message.content
    : (message.content as { text?: string }[]).map((block) => block.text ?? "").join("");
const isSummary = (request: Request) => request.messages.some((message) => text(message).startsWith("<conversation>"));
/** What two conversations on the same words share: not their folders, times and ids. */
const said = ({ messages }: Request, cwd: string) =>
  messages.map((message) => [message.role, text(message).replaceAll(cwd, "/work")]);

test("a turn goes on from exactly what the last one was sent", async () => {
  using dir = folder();
  const talk = new Conversation(dir.path);
  await talk.ask("one");
  await talk.ask("run `echo hi`");
  await talk.ask("three");
  const requests = talk.requests();
  expect(requests).toHaveLength(4);
  for (const [at, request] of requests.entries()) {
    const before = requests[at - 1]?.messages ?? [];
    expect(request.messages.slice(0, before.length)).toEqual(before);
  }
});

test("a bot keeps the part about itself it first got", async () => {
  using dir = folder();
  const log = join(dir.path, "requests.jsonl");
  const talk: SessionEntry[] = [];
  let sessionId: string | undefined;
  const turn = async (text: string, prompt: string) => {
    const env = { AGENT_HUB_PI_FAKE_LOG: log };
    const turn = await ask(dir.path, text, { bot: { prompt }, entries: talk, sessionId }, env);
    await turn.ended();
    sessionId = (await turn.until("ready")).sessionId;
    talk.push(...turn.all("entry").map(({ entry }) => entry));
    return JSON.parse(readFileSync(log, "utf8").trim().split("\n").at(-1)!) as Request;
  };
  const first = await turn("one", "You are Keeper.\nMemory: nothing yet.");
  // Its memory changed meanwhile: what was sent is sent again as it was, and nothing about it.
  const second = await turn("two", "You are Keeper.\nMemory: the index.");
  expect(second.messages.slice(0, first.messages.length)).toEqual(first.messages);
  expect(second.messages.slice(first.messages.length).map((message) => message.role)).toEqual(["assistant", "user"]);
  expect(JSON.stringify(first)).toContain("Memory: nothing yet.");
  expect(JSON.stringify(second)).not.toContain("Memory: the index.");
});

test("killed while it writes, it goes on from the message", async () => {
  using dir = folder();
  const talk = new Conversation(dir.path);
  await talk.ask("one");
  await talk.cut("recite", (turn) => turn.until("text"));
  await talk.ask("go on");
  const [, before, after] = talk.requests();
  // The half reply was never the model's: nothing of it comes back.
  expect(after!.messages.slice(0, -1)).toEqual(before!.messages);
  expect(text(after!.messages.at(-1)!)).toBe("go on");
});

test("killed while a tool runs, the call has no result", async () => {
  using dir = folder();
  const talk = new Conversation(dir.path);
  await talk.ask("one");
  await talk.cut("slow", (turn) => turn.until("tool_start"));
  await talk.ask("go on");
  const [, before, after] = talk.requests();
  expect(after!.messages.slice(0, before!.messages.length)).toEqual(before!.messages);
  const [call, result, prompt, ...rest] = after!.messages.slice(before!.messages.length);
  expect(call).toMatchObject({ role: "assistant", content: [{ text: "One moment." }, { type: "toolCall", name: "bash" }] });
  expect(result).toMatchObject({ role: "toolResult", isError: true, content: [{ text: "No result provided" }] });
  expect([text(prompt!), rest.length]).toEqual(["go on", 0]);
});

/** A conversation the small model has no room for. */
async function long(cwd: string) {
  const talk = new Conversation(cwd);
  for (const part of ["first", "second", "third"]) await talk.ask(`${part}, take your time ${"filler ".repeat(6000)}`);
  return talk;
}

test("a smaller model summarizes first, and killed meanwhile it does so again", async () => {
  using dir = folder();
  using other = folder();
  const [talk, control] = await Promise.all([long(dir.path), long(other.path)]);
  const stored = talk.entries.length;
  await talk.cut("go on", () => talk.asked(isSummary), "fake/small");
  // Nothing of the turn was stored, the message neither: the app sends it again.
  expect(talk.entries).toHaveLength(stored);
  const [turn] = await Promise.all([talk.ask("go on", "fake/small"), control.ask("go on", "fake/small")]);
  expect(turn.all("compacted")).toHaveLength(1);

  const [sent, same] = [talk.requests().at(-1)!, control.requests().at(-1)!];
  expect(said(sent, dir.path)).toEqual(said(same, other.path));
  expect(sent.model).toBe("small");
  const texts = sent.messages.filter((message) => message.role !== "system").map(text);
  expect(texts[0]).toContain("Summary: it went well.");
  expect(texts.some((one) => one.startsWith("first, "))).toBe(false);
  expect(texts.at(-1)).toBe("go on");

  // One more entry: the older ones stay stored, and aren't sent again.
  expect(talk.entries.filter((entry) => entry.type === "compaction")).toHaveLength(1);
  await talk.ask("and then", "fake/small");
  const next = talk.requests().at(-1)!;
  expect(next.messages.slice(0, sent.messages.length)).toEqual(sent.messages);
  expect(next.messages.some((message) => text(message).startsWith("first, "))).toBe(false);
}, 60_000);

/** What the app gives of a summarized conversation: from what the last summary keeps. */
function cut(entries: SessionEntry[]) {
  const compaction = entries.findLast((entry) => entry.type === "compaction")!;
  return entries.slice(entries.findIndex((entry) => entry.id === compaction.firstKeptEntryId));
}

test("given only what the summary keeps, the model is sent the same", async () => {
  using dir = folder();
  const tools = [{ name: "mcp__demo__look", description: "Looks.", inputSchema: { type: "object" }, searched: true }];
  const talk = new Conversation(dir.path, {}, tools);
  // A tool it searches for before the summary stays loaded.
  await talk.ask(`call tool_search {"query":"look"}`);
  for (const part of ["first", "second", "third"]) await talk.ask(`${part}, take your time ${"filler ".repeat(6000)}`);
  await talk.ask("go on", "fake/small");
  const kept = cut(talk.entries);
  expect(kept.length).toBeLessThan(talk.entries.length);
  expect(kept[0]!.parentId).not.toBeNull();

  const next = async (entries: SessionEntry[]) => {
    talk.entries.splice(0, Infinity, ...entries);
    await talk.ask("and then", "fake/small");
    return talk.requests().at(-1)!;
  };
  const all = [...talk.entries];
  const whole = await next(all);
  const short = await next(cut(all));
  const bare = (request: Request) => request.messages.map(({ timestamp, ...message }) => message);
  expect(bare(short)).toEqual(bare(whole));
  const loaded = short.messages.flatMap((message) => (message.toolsAdded ?? []) as { name: string }[]);
  expect(loaded.map((tool) => tool.name)).toContain("mcp__demo__look");
}, 60_000);

test("a stop while it summarizes ends the turn", async () => {
  using dir = folder();
  const talk = await long(dir.path);
  const turn = new Turn(dir.path, { AGENT_HUB_PI_FAKE_LOG: join(dir.path, "requests.jsonl") });
  turn.send(open(dir.path, { model: "fake/small", entries: talk.entries }));
  turn.send({ type: "prompt", text: "go on" });
  await talk.asked(isSummary);
  turn.send({ type: "abort" });
  expect((await turn.until("settled")).error).toBe("Stopped");
  expect(turn.all("compacted")).toEqual([]);
}, 60_000);

test("cut back to an entry, it goes on as if the rest never was", async () => {
  using dir = folder();
  const talk = new Conversation(dir.path);
  await talk.ask("one");
  const kept = talk.entries.length;
  await talk.ask("zebra");
  talk.entries.splice(kept);
  const turn = await talk.ask("what did I say");
  expect(turn.text()).toBe("You said: one");
  expect(JSON.stringify(talk.requests().at(-1))).not.toContain("zebra");
});

test("no session file is written anywhere", async () => {
  using dir = folder();
  const talk = new Conversation(dir.path);
  await talk.ask("one");
  await talk.cut("slow", (turn) => turn.until("tool_start"));
  await talk.ask("go on");
  const files = readdirSync(dir.path, { recursive: true }).map(String);
  expect(files.filter((file) => file.endsWith(".jsonl"))).toEqual(["requests.jsonl"]);
  expect(files.some((file) => /sessions?$/.test(file))).toBe(false);
});

test("what a summary is made of starts each web result with where it came from", async () => {
  using dir = folder();
  const page = `<title>Long</title><p>${"word ".repeat(8000)}</p>`;
  using server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response(page, { headers: { "content-type": "text/html" } }) });
  const talk = new Conversation(dir.path, { AGENT_HUB_PAGE_HOST: `pages.test=127.0.0.1:${server.port}` });
  await talk.ask(`call read_page {"url":"http://pages.test/long"}`);
  for (const part of ["first", "second"]) await talk.ask(`${part}, take your time ${"filler ".repeat(6000)}`);
  await talk.ask("go on", "fake/small");
  const summarized = talk.requests().find(isSummary)!;
  expect(summarized.messages.map(text).join("\n")).toContain("Source: http://pages.test/long");
}, 60_000);
