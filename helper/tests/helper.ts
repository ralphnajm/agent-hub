// Plays the app's side to the built executable, with the fake model.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import type { FromApp, FromHelper, Open, Ran } from "../src/protocol.ts";

export const HELPER = process.env.HELPER ?? join(import.meta.dir, "../../target/helper/bin/agent-hub-pi");

export type Said<T extends FromHelper["type"]> = Extract<FromHelper, { type: T }>;

export class Turn {
  readonly said: FromHelper[] = [];
  /** Runs a bot's commands as the app does, each to its end. */
  runsCommands = false;
  private readonly child;
  private waiting: (() => void)[] = [];
  private stderr: Promise<string>;

  /** `group` starts it in a process group of its own, as the app does. */
  constructor(cwd: string, env: Record<string, string> = {}, group = false) {
    this.child = Bun.spawn([HELPER], {
      detached: group,
      cwd,
      env: { PATH: process.env.PATH, HOME: join(cwd, "home"), AGENT_HUB_PI_FAKE_MODEL: "1", ...env },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    this.stderr = new Response(this.child.stderr).text();
    createInterface({ input: Readable.fromWeb(this.child.stdout as never) }).on("line", (line) => {
      const said = JSON.parse(line) as FromHelper;
      this.said.push(said);
      if (this.runsCommands && said.type === "tool_call" && said.name === "bash_run") this.runCommand(said);
      for (const wake of this.waiting.splice(0)) wake();
    });
    void this.child.exited.then(() => {
      for (const wake of this.waiting.splice(0)) wake();
    });
  }

  send(message: FromApp) {
    this.child.stdin.write(`${JSON.stringify(message)}\n`);
    this.child.stdin.flush();
  }

  private runCommand({ id, args }: Said<"tool_call">) {
    const { command, folder, env } = args as { command: string; folder: string; env: Record<string, string> };
    const done = Bun.spawnSync(["bash", "-c", `{ ${command}\n} 2>&1`], { cwd: folder, env: { ...process.env, ...env } });
    const log = join(mkdtempSync(join(tmpdir(), "agent-hub-pi-log-")), "p.log");
    writeFileSync(log, done.stdout);
    this.send({ type: "tool_progress", id, text: log });
    this.answer(id, { bytes: done.stdout.length, code: done.exitCode ?? 1 });
  }

  /** The app's answer to `bash_run`. */
  answer(id: string, ran: Ran) {
    this.send({ type: "tool_result", id, content: [{ type: "text", text: JSON.stringify(ran) }] });
  }

  close() {
    this.child.stdin.end();
  }

  get pid() {
    return this.child.pid;
  }

  /** Ends it as a crash does: nothing it still had to say comes. */
  async kill() {
    this.child.kill("SIGKILL");
    await this.child.exited;
  }

  /** The first message of `type` that `which` picks. */
  async until<T extends FromHelper["type"]>(type: T, which: (said: Said<T>) => boolean = () => true): Promise<Said<T>> {
    for (;;) {
      const found = this.said.find((said): said is Said<T> => said.type === type && which(said as Said<T>));
      if (found) return found;
      if (this.child.exitCode !== null) throw new Error(`The helper ended first: ${await this.stderr}`);
      await new Promise<void>((resolve) => this.waiting.push(resolve));
    }
  }

  async ended() {
    const code = await this.child.exited;
    return { code, stderr: await this.stderr };
  }

  all<T extends FromHelper["type"]>(type: T): Said<T>[] {
    return this.said.filter((said): said is Said<T> => said.type === type);
  }

  text() {
    return this.all("text")
      .map((said) => said.delta)
      .join("");
  }
}

export function folder() {
  const path = mkdtempSync(join(tmpdir(), "agent-hub-pi-test-"));
  return { path, [Symbol.dispose]: () => rmSync(path, { recursive: true, force: true }) };
}

export function open(cwd: string, more: Partial<Open> = {}): Open {
  const agentDir = join(cwd, "agent-dir");
  return { type: "open", cwd, agentDir, systemPrompt: "Be brief.", tools: [], entries: [], ...more };
}

/** A whole turn on `text`. */
export async function ask(cwd: string, text: string, more: Partial<Open> = {}, env: Record<string, string> = {}) {
  const turn = new Turn(cwd, env);
  turn.send(open(cwd, more));
  turn.send({ type: "prompt", text });
  await turn.until("settled");
  return turn;
}
