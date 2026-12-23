// `search_web` on GPT, against a stand-in for OpenAI on this machine that
// answers a search as the real one did (fixtures/search-chatgpt.json).
import { expect, test } from "bun:test";
import { chmodSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fromSearch } from "../src/chatgpt.ts";
import { found, type Search, SEARCHES, webTools } from "../src/web.ts";
import type { SessionEntry } from "@earendil-works/pi-coding-agent";
import type { Open } from "../src/protocol.ts";
import { folder, open, Turn } from "./helper.ts";

const RECORDED = readFileSync(join(import.meta.dir, "fixtures/search-chatgpt.json"), "utf8");

const jwt = (name: string) =>
  `eyJhbGciOiJub25lIn0.${btoa(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "account-fake" }, name }))}.c2ln`;
const token = (name: string) => ({ provider: "openai-codex", access: jwt(name), expires: Date.now() + 3_600_000 });

const usage = { input_tokens: 10, output_tokens: 2, total_tokens: 12, input_tokens_details: { cached_tokens: 0 } };
const completed = { type: "response.completed", response: { id: "resp_1", status: "completed", usage } };

function says(text: string) {
  const item = { type: "message", id: "msg_1", role: "assistant", status: "completed" };
  const part = { type: "output_text", text, annotations: [] };
  return [
    { type: "response.output_item.added", output_index: 0, item: { ...item, status: "in_progress", content: [] } },
    { type: "response.content_part.added", output_index: 0, content_index: 0, part: { ...part, text: "" } },
    { type: "response.output_text.delta", output_index: 0, content_index: 0, delta: text },
    { type: "response.output_item.done", output_index: 0, item: { ...item, content: [part] } },
    completed,
  ];
}

function searches(args: object) {
  const item = { type: "function_call", id: "fc_1", call_id: "call_1", name: "search_web" };
  return [
    { type: "response.output_item.added", output_index: 0, item: { ...item, arguments: "" } },
    { type: "response.output_item.done", output_index: 0, item: { ...item, arguments: JSON.stringify(args) } },
    completed,
  ];
}

interface Does {
  args?: object;
  /** The answer to each search, the recorded one by default. */
  search?: () => Response | Promise<Response>;
  /** How full the plan's window is, by the model's replies. */
  used?: number;
}

/** A model that searches once and then answers, and the search. */
function standInFor(does: Does = {}) {
  const openai = {
    refused: new Set<string>(),
    searched: [] as { body: any; headers: Headers }[],
    /** What the model was asked, request by request. */
    asked: [] as { input: any[] }[],
  };
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const path = new URL(request.url).pathname;
      const access = request.headers.get("authorization")?.replace(/^Bearer /, "") ?? "";
      if (request.headers.get("upgrade")) return new Response("", { status: 404 });
      if (openai.refused.has(access)) return Response.json({ error: { message: "Unauthorized" } }, { status: 401 });
      if (path === "/backend-api/codex/alpha/search") {
        openai.searched.push({ body: await request.json(), headers: request.headers });
        return does.search?.() ?? new Response(RECORDED);
      }
      const sent = await request.bytes();
      const zipped = request.headers.get("content-encoding") === "zstd";
      const body = JSON.parse(new TextDecoder().decode(zipped ? Bun.zstdDecompressSync(sent) : sent));
      openai.asked.push(body);
      const last = body.input.at(-1);
      const wanted = last.role === "user" && JSON.stringify(last.content).includes("look it up");
      const events = wanted ? searches(does.args ?? { query: "rust 1.90" }) : says("Done");
      return new Response(events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join(""), {
        headers: {
          "content-type": "text/event-stream",
          "x-codex-primary-used-percent": String(does.used ?? 40),
          "x-codex-primary-window-minutes": "300",
        },
      });
    },
  });
  const env = { AGENT_HUB_PI_FAKE_MODEL: "", AGENT_HUB_CHATGPT_URL: `http://127.0.0.1:${server.port}` };
  return Object.assign(openai, { env, [Symbol.dispose]: () => void server.stop(true) });
}

async function run(openai: ReturnType<typeof standInFor>) {
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  turn.send(open(dir.path, { token: token("first") }));
  turn.send({ type: "prompt", text: "look it up" });
  await turn.until("settled");
  return turn;
}

test("a search sends only what's searched for, and gives its sources first", async () => {
  using openai = standInFor({ args: { query: "rust 1.90", domains: ["blog.rust-lang.org"] } });
  const turn = await run(openai);
  const [{ body, headers }] = openai.searched as [(typeof openai.searched)[number]];
  const ready = await turn.until("ready");
  expect(body).toEqual({
    id: ready.sessionId,
    model: ready.model!.split("/")[1],
    commands: { search_query: [{ q: "rust 1.90", domains: ["blog.rust-lang.org"] }] },
    settings: { external_web_access: true },
    max_output_tokens: 4000,
  });
  expect(headers.get("authorization")).toBe(`Bearer ${jwt("first")}`);
  expect(headers.get("chatgpt-account-id")).toBe("account-fake");
  const [end] = turn.all("tool_end");
  expect(end!.isError).toBe(false);
  expect(end!.output).toStartWith("Web search: rust 1.90\n");
  expect(end!.output).toContain(
    "Sources:\n1. [Announcing Rust 1.90.0 | Rust Blog](https://blog.rust-lang.org/2025/09/18/Rust-1.90.0/)\n2. ",
  );
  expect(end!.output.indexOf("Sources:")).toBeLessThan(400);
  expect(end!.output).toContain("rustup update stable");
  expect(end!.output).not.toMatch(/[\uE000-\uF8FF]/);
  expect((await turn.until("settled")).error).toBeUndefined();
});

test("a refused token is replaced once, and the search made again", async () => {
  let asked = 0;
  using openai = standInFor({
    search: () => (++asked === 1 ? Response.json({}, { status: 401 }) : new Response(RECORDED)),
  });
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  const first = token("first");
  turn.send(open(dir.path, { token: first }));
  turn.send({ type: "prompt", text: "look it up" });
  expect((await turn.until("token_needed")).refused).toBe(first.expires);
  turn.send({ type: "token", token: token("new") });
  await turn.until("settled");
  expect(openai.searched.map((search) => search.headers.get("authorization"))).toEqual([
    `Bearer ${jwt("first")}`,
    `Bearer ${jwt("new")}`,
  ]);
  expect(turn.all("tool_end")[0]!.isError).toBe(false);
});

test("a search the plan's limit refuses says so, and tells the app", async () => {
  const refusal = readFileSync(join(import.meta.dir, "fixtures/usage-limit.json"), "utf8");
  using openai = standInFor({ search: () => new Response(refusal, { status: 429 }) });
  const turn = await run(openai);
  expect(turn.all("tool_end")[0]).toMatchObject({ isError: true, output: "The ChatGPT plan's limit refused the search" });
  expect(turn.all("limits").some((said) => said.limits.limited)).toBe(true);
});

test("at a used-up limit nothing is searched", async () => {
  using openai = standInFor({ used: 100 });
  const turn = await run(openai);
  expect(openai.searched).toEqual([]);
  expect(turn.all("tool_end")[0]!.output).toContain("limit is used up");
  // Nor is the model asked what to do with that.
  expect(openai.asked).toHaveLength(1);
  expect((await turn.until("settled")).error).toContain("usage limit is used up");
});

test("an answer of an unknown shape, or a failure, is an error the turn goes on from", async () => {
  for (const [answer, error] of [
    [() => Response.json({ items: [] }), "a way Hub doesn't know"],
    [() => new Response("<html>"), "a way Hub doesn't know"],
    [() => new Response("account-fake", { status: 500 }), "ChatGPT's search answered 500"],
  ] as const) {
    using openai = standInFor({ search: answer });
    const turn = await run(openai);
    const [end] = turn.all("tool_end");
    expect(end!.isError).toBe(true);
    expect(end!.output).toContain(error);
    expect(end!.output).not.toContain("account-fake");
    expect(turn.text()).toBe("Done");
  }
});

test("a stop ends a search", async () => {
  using openai = standInFor({ search: () => new Promise<Response>(() => {}) });
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  turn.send(open(dir.path, { token: token("first") }));
  turn.send({ type: "prompt", text: "look it up" });
  while (openai.searched.length === 0) await Bun.sleep(20);
  turn.send({ type: "abort" });
  expect((await turn.until("settled")).error).toBeDefined();
  expect((await turn.ended()).code).toBe(0);
});

test(`a turn searches ${SEARCHES} times at most, and only a model with a search is offered it`, async () => {
  let ran = 0;
  const search: Search = async () => (ran++, { sources: [], text: "" });
  const [tool] = webTools(search);
  const call = () => tool!.execute("id", { query: "q" }, undefined, undefined, undefined as never);
  for (let at = 0; at < SEARCHES; at++) await call();
  await expect(call()).rejects.toThrow("its limit");
  expect(ran).toBe(SEARCHES);
  expect(webTools().map((tool) => tool.name)).toEqual(["read_page"]);
});

test("sources are links to web pages only, each once, whatever their titles say", () => {
  const said = found("q", {
    sources: [
      { title: "A ] [b](x)\nnext", url: "https://a.test/(1)" },
      { title: "Twice", url: "https://b.test/" },
      { title: "Twice", url: "https://b.test/" },
      { title: "Script", url: "javascript:alert(1)" },
      { url: "https://c.test/page" },
    ],
    text: "",
  });
  expect(said).toContain("1. [A b (x) next](https://a.test/%281%29)\n2. [Twice](https://b.test/)\n3. [c.test](https://c.test/page)\n</");
  expect(found("q", { sources: [], text: " " })).toBe("Web search: q\nNo results.");
  expect(() => fromSearch({ results: [] })).toThrow("doesn't know");
});

const FAKE_CLAUDE = join(import.meta.dir, "../../scripts/fake-claude.py");

/** A conversation as the app keeps it: each turn a new process, given every entry so far. */
function conversation(cwd: string, env: Record<string, string>) {
  const entries: SessionEntry[] = [];
  let sessionId: string | undefined;
  return {
    entries,
    /** A turn on `text`; with `cut`, killed once that holds. */
    async ask(text: string, more: Partial<Open>, cut?: () => boolean) {
      const turn = new Turn(cwd, env);
      turn.send(open(cwd, { entries, sessionId, ...more }));
      turn.send({ type: "prompt", text });
      if (cut) {
        while (!cut()) await Bun.sleep(20);
        await turn.kill();
      } else {
        await turn.until("settled");
        await turn.ended();
        expect(turn.all("settled")[0]!.error).toBeUndefined();
      }
      sessionId = (await turn.until("ready")).sessionId;
      entries.push(...turn.all("entry").map((said) => said.entry));
      return turn;
    },
  };
}

/** The tools a request tells the model of, which pi puts among its input. */
const declared = (request: { input: any[] }) =>
  request.input.flatMap((item) => item.tools ?? []).map((tool: { name: string }) => tool.name);

const outputs = (request: { input: any[] }) =>
  request.input.filter((item) => item.type === "function_call_output").map((item) => String(item.output));

test("a search's result goes on with the conversation, to Claude and back", async () => {
  using openai = standInFor();
  using dir = folder();
  chmodSync(FAKE_CLAUDE, 0o755);
  const log = join(dir.path, "claude.jsonl");
  const env = { ...openai.env, FAKE_CLAUDE_PLAN: "max", FAKE_CLAUDE_LOG: log, TMPDIR: dir.path };
  const talk = conversation(dir.path, env);
  const gpt = { token: token("first") };
  await talk.ask("look it up", gpt);
  const [result] = outputs(openai.asked.at(-1)!);
  expect(result).toContain("Announcing Rust 1.90.0");

  // A new process has the same result to send, as text.
  await talk.ask("and then", gpt);
  expect(outputs(openai.asked.at(-1)!)).toEqual([result!]);

  const claude = await talk.ask("search rust", { model: "claude-code/claude-sonnet-5-5", claude: { command: FAKE_CLAUDE, models: [], discover: true } });
  expect(claude.all("tool_end")[0]!.output).toContain("Announcing Rust 1.90.0");
  expect((await claude.until("ready")).model).toStartWith("claude-code/");

  await talk.ask("back again", gpt);
  const back = openai.asked.at(-1)!;
  expect(declared(back)).toEqual(declared(openai.asked[0]!));
  expect(declared(back)).toEqual(expect.arrayContaining(["search_web", "read_page"]));
  const [first, second] = outputs(back);
  expect(first).toBe(result!);
  expect(second).toStartWith("Web search: rust\n");
}, 60_000);

test("killed in the middle of a search, the call has no result and the conversation goes on", async () => {
  using openai = standInFor({ search: () => new Promise<Response>(() => {}) });
  using dir = folder();
  const talk = conversation(dir.path, openai.env);
  const gpt = { token: token("first") };
  await talk.ask("look it up", gpt, () => openai.searched.length > 0);
  await talk.ask("go on", gpt);
  expect(outputs(openai.asked.at(-1)!)).toEqual(["No result provided"]);
});

test("a conversation from before the web tools gets them", async () => {
  using openai = standInFor();
  using dir = folder();
  const talk = conversation(dir.path, openai.env);
  const gpt = { token: token("first") };
  await talk.ask("hello", gpt);
  // As an earlier release stored it: told of pi's own tools only.
  let stripped = 0;
  for (const entry of talk.entries) {
    const message = (entry as { message?: { toolsAdded?: { name: string }[] } }).message;
    if (!message?.toolsAdded) continue;
    const kept = message.toolsAdded.filter((tool) => !["search_web", "read_page"].includes(tool.name));
    stripped += message.toolsAdded.length - kept.length;
    message.toolsAdded = kept;
  }
  expect(stripped).toBe(2);
  const turn = await talk.ask("look it up", gpt);
  expect(turn.all("tool_end")[0]!.isError).toBe(false);
});
