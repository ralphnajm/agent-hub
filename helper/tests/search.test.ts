// `search_web` on GPT, against a stand-in for OpenAI on this machine that
// answers a search as the real one did (fixtures/search-chatgpt.json).
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fromSearch } from "../src/chatgpt.ts";
import { found, type Search, SEARCHES, webTools } from "../src/web.ts";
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
      const body = new TextDecoder().decode(zipped ? Bun.zstdDecompressSync(sent) : sent);
      const events = body.includes("function_call_output") ? says("Done") : searches(does.args ?? { query: "rust 1.90" });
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
