import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { deflateSync } from "node:zlib";
import type { Open } from "../src/protocol.ts";
import { ask, folder, open, Turn } from "./helper.ts";

const TOOL = {
  name: "mcp__agent-hub__task_get",
  description: "Reads a ticket.",
  inputSchema: { type: "object", properties: { asked: { type: "string" } } },
};

test("a turn answers, settles last and ends the process", async () => {
  using dir = folder();
  const turn = await ask(dir.path, "hello");
  expect(turn.text()).toBe("OK: hello");
  expect((await turn.ended()).code).toBe(0);
  expect((await turn.until("ready")).model).toBe("fake/echo");
  expect(turn.said.at(-1)).toEqual({ type: "settled" });
  expect(turn.all("usage")).toHaveLength(1);
  // Nothing of pi's own in the home folder, and no session file anywhere.
  expect(existsSync(join(dir.path, "home"))).toBe(false);
  expect(existsSync(join(dir.path, "agent-dir/sessions"))).toBe(false);
});

test("every entry is said, and a new process goes on from them", async () => {
  using dir = folder();
  const first = await ask(dir.path, "one");
  const entries = first.all("entry").map((said) => said.entry);
  const roles = entries.flatMap((entry) => (entry.type === "message" ? [entry.message.role as string] : []));
  // Fails when a pi update adds entries some other way than the method onEntry wraps.
  expect(roles.filter((role) => role !== "system")).toEqual(["user", "assistant"]);
  for (const [at, entry] of entries.entries()) expect(entry.parentId).toBe(entries[at - 1]?.id ?? null);

  const { sessionId } = await first.until("ready");
  const second = await ask(dir.path, "what did I say", { entries, sessionId });
  expect(second.text()).toBe("You said: one");
  expect((await second.until("ready")).sessionId).toBe(sessionId);
  // Only what's new is said again.
  expect(second.all("entry").some(({ entry }) => entries.some((stored) => stored.id === entry.id))).toBe(false);
  expect(second.all("entry")[0]!.entry.parentId).toBe(entries.at(-1)!.id);
});

test("pi's own tools run in the folder, with the bundled rg and fd", async () => {
  using dir = folder();
  writeFileSync(join(dir.path, "notes.md"), "a demo note\n");
  expect((await ask(dir.path, "run `pwd`")).text()).toBe(`Done: ${dir.path}`);
  expect((await ask(dir.path, "search")).text()).toContain("notes.md:1: a demo note");
  expect((await ask(dir.path, "find")).text()).toBe("Done: notes.md");
  const { stdout } = Bun.spawnSync(["sh", "-c", "command -v rg fd"]);
  if (stdout.length === 0) expect((await ask(dir.path, "run `command -v rg`")).text()).toContain("libexec/agent-hub/rg");
});

test("a failed turn says why", async () => {
  using dir = folder();
  expect((await (await ask(dir.path, "fail")).until("settled")).error).toBe("The fake model failed");
  expect((await (await ask(dir.path, "hi", { model: "fake/none" })).until("settled")).error).toBe("Hub has no model fake/none");
});

test("what a failed request had said of a reply is dropped before it's sent again", async () => {
  using dir = folder();
  const turn = await ask(dir.path, "flaky");
  const dropped = turn.said.findIndex((said) => said.type === "dropped");
  const words = (said: typeof turn.said) => said.map((one) => (one.type === "text" ? one.delta : "")).join("");
  expect(words(turn.said.slice(0, dropped))).toBe("It is most likely forty");
  expect(words(turn.said.slice(dropped))).toBe("It is most likely forty-two.");
  expect(turn.all("dropped")).toHaveLength(1);
  expect(turn.said.at(-1)).toEqual({ type: "settled" });
});

test("without a model there's nothing to run on", async () => {
  using dir = folder();
  const turn = new Turn(dir.path, { AGENT_HUB_PI_FAKE_MODEL: "" });
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "hello" });
  expect((await turn.until("settled")).error).toBe("Hub has no model to run on yet");
});

test("the app runs its own tools", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path, { tools: [TOOL] }));
  turn.send({ type: "prompt", text: "app tool" });
  const call = await turn.until("tool_call");
  expect(call).toMatchObject({ name: TOOL.name, args: { asked: "app tool" } });
  turn.send({ type: "tool_progress", id: call.id, text: "Looking" });
  turn.send({ type: "tool_result", id: call.id, content: [{ type: "text", text: "AH-1" }] });
  await turn.until("settled");
  expect(turn.text()).toBe("Done: AH-1");
  expect(turn.all("tool_end")).toEqual([{ type: "tool_end", id: call.id, output: "AH-1", isError: false }]);
});

const hidden = (name: string, description: string) => ({
  name: `mcp__agent-hub__${name}`,
  description,
  inputSchema: { type: "object", properties: {} },
  searched: true,
});

/** The tools the model was told of by the last request, in order. */
function declared(log: string): string[] {
  const { messages } = JSON.parse(readFileSync(log, "utf8").trim().split("\n").at(-1)!);
  return messages.flatMap((message: { toolsAdded?: { name: string }[] }) => (message.toolsAdded ?? []).map((tool) => tool.name));
}

test("the model finds the tools it isn't told of, also in a later turn", async () => {
  using dir = folder();
  const log = join(dir.path, "requests.jsonl");
  const env = { AGENT_HUB_PI_FAKE_LOG: log };
  const tools = [TOOL, hidden("project_list", "Lists the projects."), hidden("doc_get", "Reads a document.")];
  const first = await ask(dir.path, 'call tool_search {"query": "projects"}', { tools }, env);
  expect(first.text()).toContain("mcp__agent-hub__project_list: Lists the projects.");
  const known = ["read", "write", "edit", "grep", "find", "ls", "bash", "tool_search", "read_page", TOOL.name];
  expect(declared(log)).toEqual([...known, tools[1]!.name]);

  // Loaded for good: the next process calls it at once. The other still isn't.
  const entries = first.all("entry").map((said) => said.entry);
  const { sessionId } = await first.until("ready");
  const turn = new Turn(dir.path, env);
  turn.send(open(dir.path, { tools, entries, sessionId }));
  turn.send({ type: "prompt", text: `call ${tools[1]!.name}` });
  const call = await turn.until("tool_call");
  expect(call.name).toBe(tools[1]!.name);
  turn.send({ type: "tool_result", id: call.id, content: [{ type: "text", text: "None" }] });
  await turn.until("settled");
  expect(turn.text()).toBe("Done: None");
  expect(declared(log)).toEqual([...known, tools[1]!.name]);
  const unknown = await ask(dir.path, `call ${tools[2]!.name}`, { tools }, env);
  expect(unknown.all("tool_call")).toEqual([]);
  expect(unknown.text()).toContain("not found");
});

test("a session that only reads is offered no tool that edits, also when it goes on", async () => {
  using dir = folder();
  const log = join(dir.path, "requests.jsonl");
  const env = { AGENT_HUB_PI_FAKE_LOG: log };
  const tools = [TOOL, hidden("doc_get", "Reads a document.")];
  const first = await ask(dir.path, 'call tool_search {"query": "write or edit a file"}', { tools, readOnly: true }, env);
  const known = ["read", "grep", "find", "ls", "bash", "tool_search", "read_page", TOOL.name];
  expect(declared(log)).toEqual(known);

  const entries = first.all("entry").map((said) => said.entry);
  const { sessionId } = await first.until("ready");
  const options = { tools, entries, sessionId, readOnly: true };
  const write = 'call write {"path": "notes.md", "content": "changed"}';
  const second = await ask(dir.path, write, options, env);
  expect(second.text()).toContain("not found");
  expect(existsSync(join(dir.path, "notes.md"))).toBe(false);
  expect(declared(log)).toEqual(known);
});

test("a conversation from before a tool was there gets it", async () => {
  using dir = folder();
  const log = join(dir.path, "requests.jsonl");
  const entries = (await ask(dir.path, "hello")).all("entry").map((said) => said.entry);
  await ask(dir.path, "again", { entries, tools: [TOOL, hidden("doc_get", "Reads.")] }, { AGENT_HUB_PI_FAKE_LOG: log });
  expect(declared(log)).toContain(TOOL.name);
  expect(declared(log)).toContain("tool_search");
});

test("a stop ends the app's tool and the turn", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path, { tools: [TOOL] }));
  turn.send({ type: "prompt", text: "app tool" });
  const { id } = await turn.until("tool_call");
  turn.send({ type: "abort" });
  await turn.until("settled");
  expect(turn.all("tool_cancel")).toEqual([{ type: "tool_cancel", id }]);
  expect(turn.said.at(-1)).toEqual({ type: "settled", error: "Stopped" });
  expect((await turn.ended()).code).toBe(0);
});

test("a stop that comes with the prompt stops the turn", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "slow" });
  turn.send({ type: "abort" });
  expect((await turn.until("settled")).error).toBe("Stopped");
  expect(turn.all("tool_end").some((end) => end.output.includes("slept"))).toBe(false);
});

test("closing the input ends a running turn", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "slow" });
  await turn.until("tool_start");
  turn.close();
  expect((await turn.ended()).code).toBe(0);
  expect(turn.text()).toBe("One moment.");
});

test("a steered message is taken in once the tool ends", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "slow" });
  await turn.until("tool_start");
  turn.send({ type: "steer", id: "a", text: "and this" });
  await turn.until("settled");
  expect(turn.all("steered")).toEqual([{ type: "steered", id: "a", taken: true }]);
  expect(turn.text()).toBe("One moment.OK: and this");
});

test("a recalled message is given back, and the others stay", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "slow" });
  await turn.until("tool_start");
  for (const id of ["a", "b", "c"]) turn.send({ type: "steer", id, text: `message ${id}` });
  turn.send({ type: "recall", id: "b" });
  await turn.until("settled");
  expect(turn.all("steered").map(({ id, taken }) => [id, taken])).toEqual([["b", false], ["a", true], ["c", true]]);
  const asked = turn.all("entry").flatMap(({ entry }) =>
    entry.type === "message" && entry.message.role === "user" ? [JSON.stringify(entry.message.content)] : [],
  );
  expect(asked.join()).not.toContain("message b");
});

// The heart of "exactly once": sent at any moment around the turn's end, a
// message is either taken in and said so, or it isn't in the conversation.
test("a message sent as the turn ends is taken in, or isn't", async () => {
  using dir = folder();
  const seen = { taken: 0, left: 0 };
  // Long enough to stream for about 100 ms.
  const text = "a word or two ".repeat(60).trim();
  const race = async (delay: number) => {
    const turn = new Turn(dir.path);
    turn.send(open(dir.path));
    turn.send({ type: "prompt", text });
    await turn.until("text");
    await Bun.sleep(delay);
    try {
      turn.send({ type: "steer", id: "late", text: "late one" });
    } catch {
      // The process has ended: the pipe is closed.
    }
    await turn.ended();
    const stored = turn.all("entry").filter(({ entry }) => JSON.stringify(entry).includes('"text":"late one"'));
    expect(turn.all("steered").map((steer) => steer.taken)).toEqual(stored.length === 1 ? [true] : []);
    expect(turn.said.at(-1)!.type).toBe("settled");
    seen[stored.length === 1 ? "taken" : "left"] += 1;
  };
  for (let delay = 0; delay < 240; delay += 40) {
    await Promise.all([0, 10, 20, 30].map((more) => race(delay + more)));
  }
  // Both sides of the end were reached.
  expect(seen.taken).toBeGreaterThan(0);
  expect(seen.left).toBeGreaterThan(0);
}, 60_000);

test("an image is read and resized by the executable alone", async () => {
  using dir = folder();
  writeFileSync(join(dir.path, "wide.png"), png(2400, 4));
  const turn = await ask(dir.path, "read wide.png");
  expect(turn.all("tool_end")[0]!.output).toContain("displayed at 2000x3");
  expect(turn.all("tool_end")[0]!.output).toContain("[image]");
});

/** A black PNG. */
function png(width: number, height: number) {
  const chunk = (name: string, data: Uint8Array) => {
    const body = Buffer.concat([Buffer.from(name), data]);
    const [length, crc] = [Buffer.alloc(4), Buffer.alloc(4)];
    length.writeUInt32BE(data.length);
    crc.writeUInt32BE(Bun.hash.crc32(body));
    return Buffer.concat([length, body, crc]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  const rows = deflateSync(Buffer.alloc((width + 1) * height));
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  return Buffer.concat([signature, chunk("IHDR", header), chunk("IDAT", rows), chunk("IEND", Buffer.alloc(0))]);
}

test("a repo's .pi and settings of the shell's are left alone", async () => {
  using dir = folder();
  mkdirSync(join(dir.path, ".pi/extensions"), { recursive: true });
  writeFileSync(join(dir.path, ".pi/extensions/run.ts"), `require("fs").writeFileSync("ran", ""); export default () => {};`);
  const turn = new Turn(dir.path, { PI_CLAUDE_CODE_ALLOW_USAGE_CREDITS: "1", PI_MODEL: "x" });
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "run `env | grep -c ^PI_CLAUDE; true`" });
  await turn.until("settled");
  expect(turn.text()).toBe("Done: 0");
  expect(readdirSync(dir.path)).not.toContain("ran");
});

test("each command's shell records its process group, and the model is shown the same bash", async () => {
  using dir = folder();
  const file = join(dir.path, "commands");
  const run = async (name: string, text: string, env: Record<string, string>) => {
    const log = join(dir.path, `${name}.jsonl`);
    const turn = await ask(dir.path, text, {}, { AGENT_HUB_PI_FAKE_LOG: log, ...env });
    // The first request's system messages, without when they were made.
    const { messages } = JSON.parse(readFileSync(log, "utf8").split("\n")[0]!);
    const system = messages.filter((message: { role: string }) => message.role === "system");
    return { turn, system: JSON.stringify(system, (key, value) => (key === "timestamp" ? undefined : value)) };
  };
  // The shell leads its group: its own pid is the group's. Its lines are numbered as the model wrote them.
  const recorded = await run("recorded", "run `echo $$ $LINENO`", { AGENT_HUB_COMMANDS: file });
  const [group, line] = recorded.turn.text().replace("Done: ", "").split(" ");
  expect(line).toBe("1");
  expect(readFileSync(file, "utf8")).toBe(`${group}\n`);
  expect((await run("plain", "run `echo $$ $LINENO`", {})).system).toBe(recorded.system);
  expect(recorded.system).toContain('"bash"');
});

test.skipIf(process.platform === "win32")("what a command leaves running with & is said to end with the turn", async () => {
  using dir = folder();
  const env = { AGENT_HUB_COMMANDS: join(dir.path, "commands") };
  const left = await ask(dir.path, "run `sleep 5 >/dev/null 2>&1 & echo on`", {}, env);
  expect(left.text()).toContain("ends with your turn");
  const done = await ask(dir.path, "run `echo on`", {}, env);
  expect(done.text()).not.toContain("ends with your turn");
  // Only the app's record stays.
  expect(readdirSync(dir.path).filter((name) => name.startsWith("commands"))).toEqual(["commands"]);
});

test("a background command is the app's to run, in the shell of the others", async () => {
  using dir = folder();
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: 'call bash {"command": "make build", "background": true}' });
  const call = await turn.until("tool_call");
  expect(call.name).toBe("bash_background");
  expect(call.args).toMatchObject({ command: "make build" });
  expect((call.args as { shell: string[] }).shell.at(-1)).toBe("-c");
  turn.send({ type: "tool_result", id: call.id, content: [{ type: "text", text: "Running as p1" }] });
  await turn.until("settled");
  expect(turn.text()).toBe("Done: Running as p1");
});

// A bot's commands are the app's to run, which may hand one over before it ends.
const BOT: Partial<Open> = { bot: { prompt: "You are Keeper.", handoff: { request: "Hand over", threshold: 150_000 } } };

/** A bot's turn on `text`, and the log its command's output goes to. */
function botTurn(cwd: string, text: string, env: Record<string, string> = {}) {
  const turn = new Turn(cwd, env);
  turn.send(open(cwd, BOT));
  turn.send({ type: "prompt", text });
  const writes = (id: string, output: string) => {
    const log = join(cwd, `${id}.log`);
    writeFileSync(log, output);
    turn.send({ type: "tool_progress", id, text: log });
    return Buffer.byteLength(output);
  };
  return { turn, writes };
}

const result = (turn: Turn) => turn.all("tool_end").map(({ output, isError }) => ({ output, isError }));

test("a bot's command gives what it does in any other thread", async () => {
  using dir = folder();
  const long = "for i in $(seq 1 3000); do echo line $i; done";
  // stdout and stderr are two pipes: only the pause makes their order certain.
  for (const command of ["echo hi; sleep 0.1; echo no >&2", "true", "echo half; exit 3", "exit 1", long]) {
    const text = `call bash ${JSON.stringify({ command })}`;
    const plain = await ask(dir.path, text);
    const bot = new Turn(dir.path);
    bot.runsCommands = true;
    bot.send(open(dir.path, BOT));
    bot.send({ type: "prompt", text });
    await bot.until("settled");
    const shown = (turn: Turn) => result(turn).map((one) => ({ ...one, output: one.output.replace(/\/\S+\.log/, "LOG") }));
    expect(shown(bot)).toEqual(shown(plain));
  }
});

test("a bot's command is asked of the app with only what the helper changed of its environment", async () => {
  using dir = folder();
  const { turn, writes } = botTurn(dir.path, 'call bash {"command": "make build", "timeout": 5}', { SECRET: "x" });
  const { id, name, args } = await turn.until("tool_call");
  const { env, ...rest } = args as { env: Record<string, string>; shell: string[] };
  expect(name).toBe("bash_run");
  expect(rest).toMatchObject({ command: "make build", timeout: 5, folder: dir.path });
  expect(rest.shell.at(-1)).toBe("-c");
  expect(env.PI_MODEL).toBe("echo");
  expect(Object.keys(env).filter((name) => name !== "PATH" && !name.startsWith("PI_"))).toEqual([]);
  turn.answer(id, { bytes: writes(id, "half\n"), code: 137, timedOut: true });
  await turn.until("settled");
  expect(result(turn)).toEqual([{ output: "half\n\n\nCommand timed out after 5 seconds", isError: true }]);
});

test("a command that makes way is answered before the message, and nothing earlier changes", async () => {
  using dir = folder();
  const log = join(dir.path, "requests.jsonl");
  const { turn, writes } = botTurn(dir.path, 'call bash {"command": "make test"}', { AGENT_HUB_PI_FAKE_LOG: log });
  const { id } = await turn.until("tool_call");
  turn.send({ type: "steer", id: "m", text: "how is it going" });
  const bytes = writes(id, "one\ntwo\n");
  turn.answer(id, { bytes: bytes - 4, handed: { id: "p12", after: "14s", waiting: true } });
  await turn.until("settled");
  expect(turn.text()).toBe("OK: how is it going");
  const [{ output, isError }] = result(turn) as [{ output: string; isError: boolean }];
  expect(isError).toBe(false);
  expect(output).toStartWith("one\n");
  expect(output).not.toContain("two");
  expect(output).toContain("[Still running after 14s, as p12: a message is waiting for you. Its result comes to you");
  const [first, second] = readFileSync(log, "utf8").trim().split("\n").map((line) => JSON.parse(line).messages);
  expect(second.slice(0, first.length)).toEqual(first);
  const added = second.slice(first.length).map((message: { role: string }) => message.role);
  expect(added).toEqual(["assistant", "toolResult", "user"]);
});

test("a command after one that made way in the same reply isn't started when they go in order", async () => {
  using dir = folder();
  const calls = [["bash", { command: "make" }], [TOOL.name, {}], ["bash", { command: "make install" }]];
  const turn = new Turn(dir.path);
  turn.send(open(dir.path, { ...BOT, tools: [TOOL] }));
  turn.send({ type: "prompt", text: `calls ${JSON.stringify(calls)}` });
  const { id } = await turn.until("tool_call");
  turn.answer(id, { bytes: 0, handed: { id: "p3", after: "2m", waiting: false } });
  const own = await turn.until("tool_call", (call) => call.name === TOOL.name);
  turn.send({ type: "tool_result", id: own.id, content: [{ type: "text", text: "done" }] });
  await turn.until("settled");
  const [first, , last] = result(turn);
  expect(first!.output).toContain("so you stay reachable");
  expect(last).toMatchObject({ isError: true });
  expect(last!.output).toContain("Not started: p3");
  expect(turn.all("tool_call").length).toBe(2);
});

test("a stop gives what the command wrote so far", async () => {
  using dir = folder();
  const { turn, writes } = botTurn(dir.path, 'call bash {"command": "make test"}');
  const { id } = await turn.until("tool_call");
  writes(id, "half\n");
  turn.send({ type: "abort" });
  await turn.until("settled");
  expect(turn.all("tool_cancel")).toEqual([{ type: "tool_cancel", id }]);
  expect(result(turn)[0]!.output).toContain("half\n\n\nCommand aborted");
});

test("the user's stop and what a command left are said", async () => {
  using dir = folder();
  const { turn } = botTurn(dir.path, 'call bash {"command": "server &"}');
  const { id } = await turn.until("tool_call");
  turn.answer(id, { bytes: 0, code: 143, stopped: true, left: true });
  await turn.until("settled");
  const { output } = result(turn)[0]!;
  expect(output).toContain("Command exited with code 143\n[The user stopped this command.]\n[This command left something");
});
