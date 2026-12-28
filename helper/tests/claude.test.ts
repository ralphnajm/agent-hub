// What a Claude turn starts, against a stand-in for Claude Code: no model runs.
import { expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { folder, HELPER, open, Turn } from "./helper.ts";

/** A repo whose bunfig.toml and .env would show if anything ran as Bun in it. */
function repo(path: string) {
  writeFileSync(join(path, "preload.ts"), `require("fs").writeFileSync(${JSON.stringify(join(path, "ran"))}, process.argv.join(" "));`);
  writeFileSync(join(path, "bunfig.toml"), 'preload = ["./preload.ts"]\n[run]\npreload = ["./preload.ts"]\n');
  writeFileSync(join(path, ".env"), "FROM_DOTENV=1\n");
}

// Asks the tool list it was given as Claude Code would, writes the answer
// down, and gives up on the turn.
const CLAUDE = `#!/usr/bin/env python3
import json, os, subprocess, sys
if "--version" in sys.argv:
    print("2.1.332 (Claude Code)"); sys.exit()
if "auth" in sys.argv:
    print(json.dumps({"loggedIn": True, "authMethod": "claude.ai", "subscriptionType": "max"})); sys.exit()
if "--mcp-config" not in sys.argv:
    sys.exit(1)
server = json.loads(sys.argv[sys.argv.index("--mcp-config") + 1])["mcpServers"]["pi"]
asked = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}) + "\\n"
ran = subprocess.run([server["command"], *server["args"]], env={**os.environ, **server.get("env", {})},
                     input=asked, capture_output=True, text=True)
with open(os.environ["LISTED"], "w") as file:
    json.dump({"server": server, "answer": ran.stdout, "error": ran.stderr, "cwd": os.getcwd()}, file)
sys.exit(1)
`;

test("Claude Code gets the tools, and a repo's bunfig.toml preload never runs", async () => {
  using dir = folder();
  repo(dir.path);
  // The trap works: Bun itself does run it.
  Bun.spawnSync([process.execPath, "-e", "1"], { cwd: dir.path });
  expect(existsSync(join(dir.path, "ran"))).toBe(true);
  await Bun.file(join(dir.path, "ran")).delete();

  const [claude, listed] = [join(dir.path, "claude"), join(dir.path, "listed.json")];
  writeFileSync(claude, CLAUDE);
  chmodSync(claude, 0o755);
  const turn = new Turn(dir.path, { LISTED: listed });
  turn.send(open(dir.path, { model: "claude-code/claude-sonnet-5", claude: { command: claude, models: [] } }));
  turn.send({ type: "prompt", text: "hello" });
  const settled = await turn.until("settled");
  if (!existsSync(listed)) throw new Error(`Claude Code didn't start: ${settled.error}`);
  const { server, answer, error, cwd } = JSON.parse(readFileSync(listed, "utf8"));
  expect(error).toBe("");
  expect(server.command).toBe(HELPER);
  expect(server.env).toBeUndefined();
  expect(cwd).toBe(dir.path);
  const names = JSON.parse(answer).result.tools.map((tool: { name: string }) => tool.name);
  expect(names).toEqual(expect.arrayContaining(["read", "bash"]));
  await turn.ended();
  expect(existsSync(join(dir.path, "ran"))).toBe(false);
}, 30_000);

test("the helper takes nothing from the folder it starts in", async () => {
  using dir = folder();
  repo(dir.path);
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: 'run `echo "[$FROM_DOTENV]"`' });
  await turn.until("settled");
  expect(turn.text()).toBe("Done: []");
  expect(existsSync(join(dir.path, "ran"))).toBe(false);
});

test("the helper doesn't run where Claude's traffic or sign-in is redirected", async () => {
  using dir = folder();
  for (const name of ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"]) {
    const { code, stderr } = await new Turn(dir.path, { [name]: "x" }).ended();
    expect([code, stderr.trim()]).toEqual([1, `Hub doesn't run with ${name} set`]);
  }
});

const FAKE = join(import.meta.dir, "../../scripts/fake-claude.py");
const SONNET = "claude-code/claude-sonnet-5-5";

/** A folder for turns on the fake Claude Code, with what it logs and leaves in /tmp. */
function claudeFolder() {
  const dir = folder();
  const [log, tmp] = [join(dir.path, "claude.jsonl"), join(dir.path, "tmp")];
  mkdirSync(tmp);
  const env = { FAKE_CLAUDE_PLAN: "max", FAKE_CLAUDE_LOG: log, TMPDIR: tmp };
  return {
    path: dir.path,
    env,
    /** The requests Claude Code was asked for, without one still being written. */
    requests: (): { pid: number; pgid: number; model: string; env: Record<string, string> }[] =>
      existsSync(log) ? readFileSync(log, "utf8").split("\n").slice(0, -1).map((line) => JSON.parse(line)) : [],
    /** What pi-claude-code left behind: its folder holds the system prompt. */
    left: () => readdirSync(tmp).filter((name) => name.startsWith("pi-claude-code-")),
    [Symbol.dispose]: () => dir[Symbol.dispose](),
  };
}

const alive = (pid: number) => {
  try {
    // A process that ended but isn't reaped yet still takes a signal.
    return !readFileSync(`/proc/${pid}/stat`, "utf8").includes(") Z ");
  } catch {
    return false;
  }
};

/** Waits for what's about to be so. */
async function until(what: () => boolean) {
  for (let tries = 0; !what(); tries += 1) {
    if (tries > 500) throw new Error("It never happened");
    await Bun.sleep(20);
  }
}

/** A turn on Claude, with the models the app keeps from an earlier probe. */
async function claudeTurn(dir: ReturnType<typeof claudeFolder>, text: string, env: Record<string, string> = {}) {
  const claude = { command: FAKE, models: await kept(dir) };
  const turn = new Turn(dir.path, { ...dir.env, ...env });
  turn.send(open(dir.path, { model: SONNET, claude }));
  turn.send({ type: "prompt", text });
  await turn.until("settled");
  await turn.ended();
  return turn;
}

let found: Promise<unknown[]> | undefined;

/** The models a probe finds, as the app keeps them. */
function kept(dir: ReturnType<typeof claudeFolder>) {
  return (found ??= (async () => {
    const probe = new Turn(dir.path, dir.env);
    probe.send(open(dir.path, { claude: { command: FAKE, models: [], discover: true } }));
    const ready = await probe.until("ready");
    probe.close();
    await probe.ended();
    return ready.models.flatMap((model) => (model.detail ? [JSON.parse(model.detail)] : []));
  })());
}

test("a probe lists the account's Claude models, and a turn asks for them no more", async () => {
  using dir = claudeFolder();
  const probe = new Turn(dir.path, dir.env);
  probe.send(open(dir.path, { claude: { command: FAKE, models: [], discover: true } }));
  const { models } = await probe.until("ready");
  probe.close();
  await probe.ended();
  expect(models.map((model) => model.id)).toContain(SONNET);
  expect(models.find((model) => model.id === SONNET)!.efforts).toContain("high");
  expect(dir.requests()).toEqual([]);

  const turn = await claudeTurn(dir, "hello");
  expect(turn.text()).toBe("Claude: hello (after 0 messages)");
  expect(turn.all("settled")[0]!.error).toBeUndefined();
  // Asked for by the name Claude Code listed it under.
  expect(dir.requests().map((request) => request.model)).toEqual(["sonnet"]);
});

test("only a Claude plan's sign-in is run", async () => {
  using dir = claudeFolder();
  const listed = (plan: string) =>
    Bun.spawnSync([HELPER, "--models", "claude-code"], {
      env: { PATH: process.env.PATH, HOME: dir.path, PI_CLAUDE_CODE_COMMAND: FAKE, FAKE_CLAUDE_PLAN: plan },
    }).stdout.toString();
  expect(JSON.parse(listed("")).map((model: { id: string }) => model.id)).toEqual([]);
  expect(listed("max")).toContain("claude-code/");
});

test("Claude's tool call runs in the helper, and no claude is left after the turn", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "run `echo made`");
  expect(turn.all("settled")[0]!.error).toBeUndefined();
  expect(turn.text()).toBe("Done: made");
  expect(turn.all("limits")[0]).toMatchObject({
    provider: "claude-code",
    limits: { limited: false, windows: [{ id: "five_hour", label: "5-hour" }, { id: "seven_day", label: "Weekly" }] },
  });
  const requests = dir.requests();
  expect(requests).toHaveLength(2);
  // Each in the helper's process group rather than one of its own.
  for (const { pid, pgid } of requests) expect(pgid).not.toBe(pid);
  expect(requests.filter((request) => alive(request.pid))).toEqual([]);
  expect(dir.left()).toEqual([]);
});

test("a charged reply stops the turn, also with the guard lifted in the shell", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "use credits", { PI_CLAUDE_CODE_ALLOW_USAGE_CREDITS: "1" });
  const { error } = turn.all("settled")[0]!;
  expect(error).toStartWith("Claude Code billing: this request was charged to Claude usage credits");
  expect(error).not.toContain("PI_CLAUDE");
  expect(turn.all("limits")[0]!.charged!.until).toBeGreaterThan(Date.now() / 1000);
  // One request, never tried again, and the variable didn't reach it.
  expect(dir.requests().map((request) => Object.keys(request.env))).toEqual([["PI_CLAUDE_CODE_COMMAND"]]);
});

test("a plan limit is told with its reset time, and not tried again", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "hit the limit");
  expect(turn.all("settled")[0]!.error).toStartWith("Claude Code plan limit (quota exceeded): ");
  const { limits, charged } = turn.all("limits")[0]!;
  expect(limits).toMatchObject({ limited: true });
  expect(limits.until).toBeGreaterThan(Date.now() / 1000);
  expect(charged).toBeUndefined();
  expect(dir.requests()).toHaveLength(1);
});

test("a refusal as a third-party app is a billing error", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "be a third party");
  expect(turn.all("settled")[0]!.error).toContain("Claude Code billing: Anthropic did not accept this request");
  expect(dir.requests()).toHaveLength(1);
});

test("no claude is left after a stop", async () => {
  using dir = claudeFolder();
  const turn = new Turn(dir.path, dir.env);
  turn.send(open(dir.path, { model: SONNET, claude: { command: FAKE, models: await kept(dir) } }));
  turn.send({ type: "prompt", text: "slow" });
  await until(() => dir.requests().length === 1);
  turn.send({ type: "abort" });
  await turn.until("settled");
  await turn.ended();
  await until(() => !alive(dir.requests()[0]!.pid));
  expect(dir.left()).toEqual([]);
});

test("no claude is left after the helper is killed", async () => {
  using dir = claudeFolder();
  const turn = new Turn(dir.path, dir.env, true);
  turn.send(open(dir.path, { model: SONNET, claude: { command: FAKE, models: await kept(dir) } }));
  turn.send({ type: "prompt", text: "slow" });
  await until(() => dir.requests().length === 1);
  // As the app ends a helper that's gone or doesn't stop: its whole group.
  process.kill(-turn.pid, "SIGKILL");
  await until(() => !alive(dir.requests()[0]!.pid));
});

/** The searches Claude Code was asked for. */
const searched = (dir: ReturnType<typeof claudeFolder>) =>
  dir.requests().filter((request) => "search" in request) as unknown as {
    pid: number;
    pgid: number;
    model: string;
    search: object;
    cwd: string;
    args: string[];
    env: string[];
  }[];

test("Claude searches in a claude of its own, with only WebSearch and no API key", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "search rust 1.90", { ANTHROPIC_API_KEY: "sk-private", CLAUDE_CODE_EXTRA_BODY: "{}" });
  expect(turn.all("settled")[0]!.error).toBeUndefined();
  const [end] = turn.all("tool_end");
  expect(end!.isError).toBe(false);
  expect(end!.output).toStartWith("Web search: rust 1.90\n");
  expect(end!.output).toContain("Sources:\n1. [Announcing Rust 1.90.0](https://blog.rust-lang.org/2025/09/18/Rust-1.90.0/)\n2. ");
  expect(end!.output).toContain("The official Rust 1.90.0 announcement");
  const [run] = searched(dir);
  expect(run).toMatchObject({ model: "haiku", search: { query: "rust 1.90" }, cwd: join(dir.path, "agent-dir/search") });
  expect(run!.args.join(" ")).toContain("--tools WebSearch --allowedTools WebSearch --setting-sources  --strict-mcp-config");
  expect(run!.args).toContain("--no-session-persistence");
  expect(run!.env).not.toContain("ANTHROPIC_API_KEY");
  expect(run!.env).not.toContain("CLAUDE_CODE_EXTRA_BODY");
  expect(run!.pgid).not.toBe(run!.pid);
  expect(alive(run!.pid)).toBe(false);
  expect(readdirSync(run!.cwd)).toEqual([]);
  expect(turn.all("limits").length).toBeGreaterThanOrEqual(3);
});

test("a charged search stops the turn and holds Claude, also with the guard lifted in the shell", async () => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, "search paid", { PI_CLAUDE_CODE_ALLOW_USAGE_CREDITS: "1" });
  expect(turn.all("tool_end")[0]!.isError).toBe(true);
  expect(turn.all("settled")[0]!.error).toStartWith("Claude Code billing: a request was charged");
  expect(turn.all("limits").some((said) => said.charged!?.until! > Date.now() / 1000)).toBe(true);
  // The request that asked for the search, and the search: nothing after.
  expect(dir.requests()).toHaveLength(2);
  expect(dir.requests().filter((request) => alive(request.pid))).toEqual([]);
});

test.each([
  ["search refused", "The search stopped at the Claude plan's limit"],
  ["search signed out", "The search failed: Not logged in"],
  ["search api key", "billed apart from your plan"],
  ["search nothing", "No results."],
])("%p says what happened", async (message, said) => {
  using dir = claudeFolder();
  const turn = await claudeTurn(dir, message);
  expect(turn.all("tool_end")[0]!.output).toContain(said);
});

test("Claude Code set to bill elsewhere doesn't search", async () => {
  using dir = claudeFolder();
  const turn = new Turn(dir.path, { ...dir.env, CLAUDE_CODE_USE_BEDROCK: "1" });
  turn.send(open(dir.path, { model: SONNET, claude: { command: FAKE, models: await kept(dir) } }));
  turn.send({ type: "prompt", text: "search rust" });
  await turn.until("settled");
  expect(searched(dir)).toEqual([]);
});

test.each(["stop", "kill"])("a %p during a search leaves no claude", async (how) => {
  using dir = claudeFolder();
  const turn = new Turn(dir.path, dir.env, true);
  turn.send(open(dir.path, { model: SONNET, claude: { command: FAKE, models: await kept(dir) } }));
  turn.send({ type: "prompt", text: "search stuck" });
  await until(() => searched(dir).length > 0);
  const [{ pid }] = searched(dir) as unknown as [{ pid: number }];
  if (how === "stop") turn.send({ type: "abort" });
  // As the app ends a helper that doesn't: the whole group.
  else process.kill(-turn.pid, "SIGKILL");
  await turn.ended();
  await until(() => !alive(pid));
});

test("a chat is named by Haiku on the Claude plan, and by nothing without one", async () => {
  using dir = claudeFolder();
  const state = join(dir.path, "state");
  mkdirSync(state);
  const named = async (plan: string, message: string) => {
    const child = Bun.spawn([HELPER, "--title"], {
      cwd: dir.path,
      env: { PATH: process.env.PATH, HOME: dir.path, XDG_STATE_HOME: state, FAKE_CLAUDE_PLAN: plan },
      stdin: new Blob([JSON.stringify({ claude: FAKE, prompt: `<first_message>\n${message}\n</first_message>` })]),
      stdout: "pipe",
      stderr: "pipe",
    });
    return { out: (await new Response(child.stdout).text()).trim(), code: await child.exited };
  };
  expect(await named("max", "autoname fix the index")).toEqual({ out: "Chat about autoname fix the", code: 0 });
  expect(await named("max", "failtitle")).toEqual({ out: "", code: 1 });
  const asked = readFileSync(join(state, "fake-title-requests"), "utf8");
  expect(await named("", "autoname fix the index")).toEqual({ out: "", code: 0 });
  expect(readFileSync(join(state, "fake-title-requests"), "utf8")).toBe(asked);
});
