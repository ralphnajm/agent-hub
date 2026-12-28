// The ChatGPT plan against a stand-in for OpenAI on this machine.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import { accountDigest, fromEvent, fromHeaders, fromResets, fromUsage, redirect, standIn } from "../src/chatgpt.ts";
import type { SignInStep } from "../src/protocol.ts";
import { ask, folder, HELPER, open, Turn } from "./helper.ts";

const fixture = (name: string) => readFileSync(join(import.meta.dir, "fixtures", name), "utf8");

/** A token as the backend's are: who it's for is in its claims. */
const jwt = (name: string) =>
  `eyJhbGciOiJub25lIn0.${btoa(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "account-fake" }, name }))}.c2ln`;
const token = (name: string, expires = Date.now() + 3_600_000) => ({ provider: "openai-codex", access: jwt(name), expires });

const HEADERS = {
  "x-codex-primary-used-percent": "40",
  "x-codex-primary-window-minutes": "300",
  "x-codex-primary-reset-at": "4102444800",
  "x-codex-credits-has-credits": "False",
  "x-codex-credits-unlimited": "False",
};

function reply(text: string) {
  const item = { type: "message", id: "msg_1", role: "assistant", status: "completed" };
  return [
    { type: "response.output_item.added", output_index: 0, item: { ...item, status: "in_progress", content: [] } },
    { type: "response.content_part.added", output_index: 0, content_index: 0, part: { type: "output_text", text: "" } },
    { type: "response.output_text.delta", output_index: 0, content_index: 0, delta: text },
    { type: "response.output_item.done", output_index: 0, item: { ...item, content: [{ type: "output_text", text, annotations: [] }] } },
    { type: "response.completed", response: { id: "resp_1", status: "completed", usage: { input_tokens: 10, output_tokens: 2, total_tokens: 12, input_tokens_details: { cached_tokens: 0 } } } },
  ];
}

/** A stand-in of one test's own: the tests run side by side. */
function standInFor(does: { websocket?: boolean; limited?: boolean } = {}) {
  const openai = {
    ...does,
    /** Access tokens the backend refuses. */
    refused: new Set<string>(),
    /** The one refresh token that still works. */
    refreshToken: "refresh-1",
    seen: [] as { path: string; authorization?: string | null }[],
    /** The banked resets, when the account has some, and what redeeming one was asked with. */
    resets: undefined as { credits?: unknown[] } | undefined,
    redeemed: [] as unknown[],
    code: "reset",
  };
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request, server) {
      const path = new URL(request.url).pathname;
      const authorization = request.headers.get("authorization");
      openai.seen.push({ path, authorization });
      if (path === "/oauth/token") {
        const form = new URLSearchParams(await request.text());
        if (form.get("refresh_token") !== openai.refreshToken) {
          return Response.json({ error: { code: "refresh_token_reused" } }, { status: 401 });
        }
        openai.refreshToken = "refresh-2";
        return Response.json({ access_token: jwt("fresh"), refresh_token: openai.refreshToken, expires_in: 3600 });
      }
      const access = authorization?.replace(/^Bearer /, "") ?? "";
      if (openai.refused.has(access)) return Response.json({ error: { message: "Unauthorized" } }, { status: 401 });
      if (path === "/backend-api/wham/usage") {
        const count = openai.resets && { rate_limit_reset_credits: { available_count: 2 } };
        return Response.json({ ...JSON.parse(fixture("usage.json")), ...count });
      }
      if (path === "/backend-api/wham/rate-limit-reset-credits") {
        if (!openai.resets?.credits) return new Response("", { status: 500 });
        return Response.json({ credits: openai.resets.credits, available_count: 2 });
      }
      if (path === "/backend-api/wham/rate-limit-reset-credits/consume") {
        openai.redeemed.push(await request.json());
        return Response.json({ code: openai.code, windows_reset: 2 });
      }
      if (path !== "/backend-api/codex/responses") return new Response("", { status: 404 });
      if (request.headers.get("upgrade")) {
        if (openai.websocket && server.upgrade(request)) return;
        return new Response("", { status: 404 });
      }
      if (openai.limited) return new Response(fixture("usage-limit.json"), { status: 429 });
      const events = reply("Hello from the stand-in").map((event) => `data: ${JSON.stringify(event)}\n\n`);
      return new Response(events.join(""), { headers: { "content-type": "text/event-stream", ...HEADERS } });
    },
    websocket: {
      message(socket) {
        const limits = { type: "codex.rate_limits", plan_type: "plus", rate_limits: { primary: { used_percent: 55, window_minutes: 300, reset_at: 4102444800 } } };
        const refusal = { type: "error", status: 429, error: JSON.parse(fixture("usage-limit.json")).error };
        for (const event of openai.limited ? [refusal] : [limits, ...reply("Hello over a socket")]) {
          socket.send(JSON.stringify(event));
        }
      },
    },
  });
  const env = { AGENT_HUB_PI_FAKE_MODEL: "", AGENT_HUB_CHATGPT_URL: `http://127.0.0.1:${server.port}` };
  return Object.assign(openai, { env, [Symbol.dispose]: () => void server.stop(true) });
}

async function helper(mode: string[], input: unknown, more: Record<string, string>) {
  const child = Bun.spawn([HELPER, ...mode], {
    env: { PATH: process.env.PATH, ...more },
    stdin: new Blob([JSON.stringify(input)]),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { out, err, code };
}

test("only an address on this machine can stand in for OpenAI", () => {
  expect(standIn({ AGENT_HUB_CHATGPT_URL: "http://127.0.0.1:1/x" })).toBe("http://127.0.0.1:1");
  for (const url of ["https://example.com", "http://example.com", "http://127.0.0.1.example.com"]) {
    expect(standIn({ AGENT_HUB_CHATGPT_URL: url })).toBeUndefined();
  }
  expect(redirect("https://auth.openai.com/oauth/token")).toBe("https://auth.openai.com/oauth/token");
});

test("the limits are read from headers, events and the usage answer, and nothing of the account", () => {
  const five = { id: "primary" as const, usedPercent: 40, minutes: 300, resetsAt: 4102444800 };
  expect(fromHeaders(HEADERS)).toEqual({ windows: [five], credits: { has: false, unlimited: false } });
  expect(fromHeaders({ "content-type": "text/plain" })).toBeUndefined();
  const usage = fromUsage(JSON.parse(fixture("usage.json")));
  expect(usage).toMatchObject({ plan: "plus", complete: true, limited: false });
  expect(usage.windows.map((window) => [window.minutes, window.usedPercent])).toEqual([[300, 12], [10080, 34]]);
  expect(JSON.stringify(usage)).not.toContain("example.com");
  expect(JSON.stringify(usage)).not.toContain("account-fake");
  expect(fromEvent({ type: "response.output_text.delta" })).toBeUndefined();
});

test("a used-up window is a limit, also when credits would pay past it", () => {
  const until = 4102444800;
  const paid = { "x-codex-credits-has-credits": "True", "x-codex-credits-unlimited": "False" };
  expect(fromHeaders({ ...HEADERS, ...paid, "x-codex-primary-used-percent": "100" })).toMatchObject({ limited: true, until });
  const primary = { used_percent: 100, window_minutes: 300, reset_at: until };
  expect(fromEvent({ type: "codex.rate_limits", rate_limits: { primary } })).toMatchObject({ limited: true, until });
  const credits = { has_credits: true, unlimited: false, balance: "9" };
  const window = { used_percent: 100, limit_window_seconds: 18000, reset_at: until };
  expect(fromUsage({ rate_limit: { allowed: true, primary_window: window }, credits })).toMatchObject({ limited: true, until });
  expect(fromUsage({ rate_limit: { allowed: false }, credits })).toMatchObject({ limited: true });
});

test("a turn runs on the plan's newest Sol, and reports its limits", async () => {
  using openai = standInFor();
  using dir = folder();
  const turn = await ask(dir.path, "hello", { token: token("first") }, openai.env);
  expect(turn.text()).toBe("Hello from the stand-in");
  const ready = await turn.until("ready");
  expect(ready.model).toStartWith("openai-codex/");
  expect(ready.model).toEndWith("-sol");
  expect(ready.models.every((model) => model.id.startsWith("openai-codex/"))).toBe(true);
  expect((await turn.until("limits")).limits.windows[0]).toMatchObject({ usedPercent: 40, minutes: 300 });
  expect((await turn.until("settled")).error).toBeUndefined();
  expect(JSON.stringify(turn.said)).not.toContain(jwt("first"));
});

test("over a websocket the limits come as events", async () => {
  using openai = standInFor({ websocket: true });
  using dir = folder();
  const turn = await ask(dir.path, "hello", { token: token("first") }, openai.env);
  expect(turn.text()).toBe("Hello over a socket");
  expect((await turn.until("limits")).limits).toMatchObject({ plan: "plus", windows: [{ usedPercent: 55 }] });
});

test.each([false, true])("a refusal for the plan's limit is told with when it ends (websocket: %p)", async (websocket) => {
  using openai = standInFor({ limited: true, websocket });
  using dir = folder();
  const turn = await ask(dir.path, "hello", { token: token("first") }, openai.env);
  const limits = turn.all("limits").find((said) => said.limits.limited);
  expect(limits?.limits).toMatchObject({ plan: "plus", until: 4102444800 });
  expect((await turn.until("settled")).error).toContain("usage limit");
  // pi doesn't try a plan's limit again.
  expect(openai.seen.filter((request) => request.path.endsWith("/responses")).length).toBeLessThanOrEqual(2);
});

test.each([false, true])("at a used-up limit nothing is sent, until its reset (websocket: %p)", async (websocket) => {
  using openai = standInFor({ websocket });
  using dir = folder();
  const usedUp = { windows: [], limited: true, until: 4102444800 };
  const held = await ask(dir.path, "hello", { token: token("first"), usedUp }, openai.env);
  expect((await held.until("settled")).error).toContain("usage limit is used up");
  expect(held.all("limits")).toEqual([{ type: "limits", limits: usedUp }]);
  expect(openai.seen).toEqual([]);
  const past = { ...usedUp, until: Math.floor(Date.now() / 1000) - 1 };
  const sent = await ask(dir.path, "hello", { token: token("first"), usedUp: past }, openai.env);
  expect((await sent.until("settled")).error).toBeUndefined();
  expect(openai.seen.length).toBeGreaterThan(0);
});

test("a token about to expire is asked of the app", async () => {
  using openai = standInFor();
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  turn.send(open(dir.path, { token: token("old", Date.now() + 1000) }));
  turn.send({ type: "prompt", text: "hello" });
  expect(await turn.until("token_needed")).toEqual({ type: "token_needed", provider: "openai-codex" });
  turn.send({ type: "token", token: token("new") });
  await turn.until("settled");
  expect(openai.seen.at(-1)!.authorization).toBe(`Bearer ${jwt("new")}`);
});

test("a refused token is replaced, and the request made again", async () => {
  using openai = standInFor();
  openai.refused.add(jwt("revoked"));
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  const revoked = token("revoked");
  turn.send(open(dir.path, { token: revoked }));
  turn.send({ type: "prompt", text: "hello" });
  expect((await turn.until("token_needed")).refused).toBe(revoked.expires);
  turn.send({ type: "token", token: token("new") });
  expect((await turn.until("settled")).error).toBeUndefined();
  expect(turn.text()).toBe("Hello from the stand-in");
});

test("without a token to give, the turn says why", async () => {
  using openai = standInFor();
  using dir = folder();
  const turn = new Turn(dir.path, openai.env);
  turn.send(open(dir.path, { token: token("old", Date.now() - 1000) }));
  turn.send({ type: "prompt", text: "hello" });
  await turn.until("token_needed");
  turn.send({ type: "token_failed", provider: "openai-codex", error: "The ChatGPT sign-in ran out" });
  expect((await turn.until("settled")).error).toBeDefined();
  const unsigned = await ask(dir.path, "hello", { model: "openai-codex/gpt-6-sol" }, openai.env);
  expect((await unsigned.until("settled")).error).toBe("Hub isn't signed in to ChatGPT");
});

test("a refresh spends the refresh token once, and its errors hold no token", async () => {
  using openai = standInFor();
  const first = await helper(["--refresh"], { refresh: "refresh-1" }, openai.env);
  expect(JSON.parse(first.out)).toMatchObject({ access: jwt("fresh"), refresh: "refresh-2" });
  const again = await helper(["--refresh"], { refresh: "refresh-1" }, openai.env);
  expect(JSON.parse(again.out)).toMatchObject({ signIn: true });
  expect(again.out + again.err).not.toContain("refresh-1");
});

test("the usage is read without the account's details", async () => {
  using openai = standInFor();
  const read = await helper(["--usage"], { access: jwt("first") }, openai.env);
  expect(JSON.parse(read.out)).toMatchObject({ plan: "plus", complete: true });
  expect(read.out).not.toContain("example.com");
  openai.refused.add(jwt("first"));
  expect(JSON.parse((await helper(["--usage"], { access: jwt("first") }, openai.env)).out)).toEqual({ refused: true });
});

const CREDIT = {
  id: "credit-1",
  reset_type: "codex_rate_limits",
  status: "available",
  granted_at: "2026-06-17T00:00:00Z",
  expires_at: "2026-07-17T00:00:00Z",
  title: "Full reset (Weekly + 5 hr)",
  profile_user_id: "@friend",
};

test("a limit beside the plan's shows under its name, and never says the plan is used up", () => {
  const window = { used_percent: 100, limit_window_seconds: 18000, reset_at: 4102444800 };
  const usage = fromUsage({
    ...JSON.parse(fixture("usage.json")),
    additional_rate_limits: [{ limit_name: "GPT-Astra", metered_feature: "astra", rate_limit: { primary_window: window } }],
  });
  expect(usage.windows.at(-1)).toEqual({ id: "astra.primary", name: "GPT-Astra", usedPercent: 100, minutes: 300, resetsAt: 4102444800 });
  expect(usage.windows.length).toBe(3);
  expect(usage.limited).toBe(false);
  expect(usage.until).toBeUndefined();
});

test("the banked resets are read with the usage, which shows without them", async () => {
  using openai = standInFor();
  const read = async () => JSON.parse((await helper(["--usage"], { access: jwt("first") }, openai.env)).out);
  expect((await read()).resets).toBeUndefined();
  expect(openai.seen.length).toBe(1);
  openai.resets = { credits: [CREDIT, { ...CREDIT, id: "spent", status: "redeemed" }, { ...CREDIT, id: "other", reset_type: "new", expires_at: null }] };
  const account = accountDigest(jwt("first"));
  expect((await read()).resets).toEqual({
    available: 2,
    account,
    credits: [
      { id: "credit-1", known: true, title: CREDIT.title, expiresAt: 1784246400 },
      { id: "other", known: false, title: CREDIT.title },
    ],
  });
  expect(account).not.toContain("account-fake");
  // They can't be listed: the windows and the count show all the same.
  openai.resets = {};
  const counted = await read();
  expect(counted.windows.length).toBe(2);
  expect(counted.resets).toEqual({ available: 2, account });
  expect(fromResets({}, undefined, account)).toBeUndefined();
});

test("a reset is redeemed for the account that offered it, with its key", async () => {
  using openai = standInFor();
  const account = accountDigest(jwt("first"));
  const redeem = async (more = {}) => {
    const run = await helper(["--reset"], { access: jwt("first"), account, credit: "credit-1", key: "key-1", ...more }, openai.env);
    return { ...run, said: run.out ? JSON.parse(run.out) : undefined };
  };
  expect((await redeem()).said).toEqual({ outcome: "reset" });
  expect(openai.redeemed).toEqual([{ redeem_request_id: "key-1", credit_id: "credit-1" }]);
  expect((await redeem({ account: "another" })).said).toEqual({ outcome: "other_account" });
  expect(openai.redeemed.length).toBe(1);
  await redeem({ credit: undefined });
  expect(openai.redeemed.at(-1)).toEqual({ redeem_request_id: "key-1" });
  openai.code = "something_new";
  const unknown = await redeem();
  expect([unknown.code, unknown.said]).toEqual([1, undefined]);
  openai.refused.add(jwt("first"));
  const refused = await redeem();
  expect(refused.said).toEqual({ refused: true });
  expect(refused.out + refused.err + unknown.err).not.toContain(jwt("first"));
});

test("a chat is named by a small model", async () => {
  using openai = standInFor();
  const named = await helper(["--title"], { prompt: "Name this", token: token("first") }, openai.env);
  expect(named.out).toBe("Hello from the stand-in");
  expect(named.code).toBe(0);
});

test("the plan's models are listed only when asked for", async () => {
  using openai = standInFor();
  const listed = JSON.parse((await helper(["--models", "openai-codex"], "", openai.env)).out) as { id: string }[];
  expect(listed.some((model) => model.id.startsWith("openai-codex/"))).toBe(true);
  expect(JSON.parse((await helper(["--models"], "", openai.env)).out)).toEqual([]);
});

test("signing in with a code says where to enter it", async () => {
  const device = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const path = new URL(request.url).pathname;
      if (path.endsWith("/usercode")) return Response.json({ device_auth_id: "d", user_code: "ABCD-1234", interval: 0 });
      if (path.endsWith("/deviceauth/token")) return Response.json({ authorization_code: "c", code_verifier: "v" });
      return Response.json({ access_token: jwt("signed"), refresh_token: "refresh-new", expires_in: 3600 });
    },
  });
  const child = Bun.spawn([HELPER, "--sign-in", "device"], {
    env: { PATH: process.env.PATH, AGENT_HUB_CHATGPT_URL: `http://127.0.0.1:${device.port}` },
    stdin: "pipe",
    stdout: "pipe",
  });
  const steps: SignInStep[] = [];
  for await (const line of createInterface({ input: Readable.fromWeb(child.stdout as never) })) steps.push(JSON.parse(line));
  await child.exited;
  void device.stop(true);
  expect(steps[0]).toMatchObject({ type: "code", code: "ABCD-1234" });
  expect(steps.at(-1)).toMatchObject({ type: "done", access: jwt("signed"), refresh: "refresh-new" });
});
