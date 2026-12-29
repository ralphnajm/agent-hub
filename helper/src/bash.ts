// pi's `bash`, as a turn here needs it. A turn is this process's whole life: a
// command that should outlive it is the app's to run (`background: true`), and
// what another leaves behind ends with the turn.
import { createReadStream, existsSync, readFileSync, rmSync } from "node:fs";
import {
  type BashOperations,
  type BashSpawnHook,
  createBashToolDefinition,
  getShellConfig,
  type ToolDefinition,
} from "@earendil-works/pi-coding-agent";
import type { Ran } from "./protocol.ts";

/** The file the app reads the commands' process groups from. */
export const COMMANDS = "AGENT_HUB_COMMANDS";
/** The app's call that runs a command in the background: no tool the model is told of. */
export const BACKGROUND = "bash_background";
/** The app's call that runs a command of a bot's, which it may answer before the command ends: no tool either. */
export const RUN = "bash_run";

const DESCRIPTION =
  "With `background: true`, for what ends but should outlive your turn (a long build or test run), Agent Hub runs the command and the call returns at once: you're told when it ends, with its last lines, and `process_logs` and `process_stop` take its id. It has no timeout. For what runs until stopped (a dev server, a watcher) use `process_start` instead. A command left running with `&` ends with your turn.";
const LEFT_RUNNING =
  "[This command left something running, which ends with your turn. To keep it going, run it with `background: true` instead of `&`.]";

const MAKES_WAY =
  "A command still running when a message comes for you, or after 2 minutes, goes on by itself: the call returns with its output so far, and its result comes to you as a message when it ends.";

type Execute = ToolDefinition["execute"];

/** Has the app run a bot's commands, so they can outlive the turn. */
export interface InApp {
  run: Execute;
  /** Counts the model's replies: the calls of one have the same number. */
  reply: () => number;
}

/** `inBackground` asks the app to run a command, and answers with what it said. `inApp` is for a bot's own thread. */
export function bash(cwd: string, inBackground: Execute, inApp?: InApp): ToolDefinition {
  const plain = createBashToolDefinition(cwd) as ToolDefinition;
  // Windows has no process groups.
  const file = process.platform === "win32" ? undefined : process.env[COMMANDS];
  let calls = 0;
  const execute = inApp ? makingWay(cwd, inApp) : undefined;
  const parameters = plain.parameters as unknown as { properties: Record<string, unknown> };
  const background = { type: "boolean", description: "Run it in the background, past your turn" };
  return {
    ...plain,
    description: [plain.description, DESCRIPTION, ...(inApp ? [MAKES_WAY] : [])].join(" "),
    parameters: { ...parameters, properties: { ...parameters.properties, background } } as ToolDefinition["parameters"],
    execute: async (id, args, signal, onUpdate, ctx) => {
      const { background, ...rest } = args as { command: string; timeout?: number; background?: boolean };
      if (background) {
        const config = getShellConfig();
        // Where the shell takes the command another way (old WSL), the app's own runs it.
        const shell = config.commandTransport === "env" ? [] : [config.shell, ...config.args];
        return inBackground(id, { command: rest.command, shell }, signal, onUpdate, ctx);
      }
      if (execute) return execute(id, rest, signal, onUpdate, ctx);
      if (!file) return plain.execute(id, rest, signal, onUpdate, ctx);
      // Each command's shell writes its process group to the app's file, to end what it leaves or what a killed
      // helper left, and to one of this call's own. On the command's own line, so line numbers stay.
      const call = ++calls;
      const record = `{ echo $$ >>"$${COMMANDS}"; echo $$ >"$${COMMANDS}.${call}"; } 2>/dev/null; `;
      const spawnHook: BashSpawnHook = (context) => ({ ...context, command: record + context.command });
      const recorded = createBashToolDefinition(cwd, { spawnHook }) as ToolDefinition;
      const mine = `${file}.${call}`;
      try {
        const result = await recorded.execute(id, rest, signal, onUpdate, ctx);
        if (!running(mine)) return result;
        return { ...result, content: [...result.content, { type: "text", text: LEFT_RUNNING }] };
      } finally {
        rmSync(mine, { force: true });
      }
    },
  };
}

/** Whether anything of the process group `file` names still runs. */
function running(file: string): boolean {
  try {
    const group = Number(readFileSync(file, "utf8"));
    return group > 1 && process.kill(-group, 0);
  } catch {
    return false;
  }
}

/**
 * pi's `bash` with its commands run by the app: pi still reads their output, cuts it and says how they ended. One the
 * app hands over is answered with its output so far.
 */
function makingWay(cwd: string, { run, reply }: InApp): Execute {
  let handed: { id: string; reply: number } | undefined;
  return async (id, args, signal, onUpdate, ctx) => {
    // pi runs the calls of a reply in order when one of them is the app's tool: what comes next may need this one.
    if (handed?.reply === reply()) {
      throw new Error(
        `[Not started: ${handed.id}, which came before it in the same reply, is still running. Run it once that has ended, if it's still needed.]`,
      );
    }
    let ran: Ran | undefined;
    const exec: BashOperations["exec"] = async (command, folder, { onData, signal, timeout, env }) => {
      if (timeout !== undefined && !(Number.isFinite(timeout) && timeout > 0)) {
        throw new Error("Invalid timeout: must be a finite number of seconds");
      }
      if (signal?.aborted) throw new Error("aborted");
      if (!existsSync(folder)) {
        throw new Error(`Working directory does not exist: ${folder}\nCannot execute bash commands.`);
      }
      const config = getShellConfig();
      const shell = config.commandTransport === "env" ? [] : [config.shell, ...config.args];
      let log = "";
      // The app says where the output goes as the command starts.
      const started: typeof onUpdate = (said) => (log = said.content.map((b) => (b.type === "text" ? b.text : "")).join(""));
      try {
        const answer = await run(id, { command, folder, shell, timeout, env: changed(env) }, signal, started, ctx);
        ran = JSON.parse(answer.content.map((b) => (b.type === "text" ? b.text : "")).join("")) as Ran;
      } catch (error) {
        if (!signal?.aborted) throw error;
        if (log) await read(log, onData);
        throw new Error("aborted");
      }
      if (ran.bytes > 0) await read(log, onData, ran.bytes);
      if (ran.timedOut) throw new Error(`timeout:${timeout}`);
      return { exitCode: ran.code ?? 0 };
    };
    const tool = createBashToolDefinition(cwd, { operations: { exec } }) as ToolDefinition;
    const result = await tool.execute(id, args, signal, onUpdate, ctx);
    const notes: string[] = [];
    if (ran?.handed) {
      handed = { id: ran.handed.id, reply: reply() };
      notes.push(stillRunning(ran.handed));
    }
    if (ran?.stopped) notes.push("[The user stopped this command.]");
    if (ran?.left) notes.push(LEFT_RUNNING);
    if (notes.length === 0) return result;
    return { ...result, content: [...result.content, ...notes.map((text) => ({ type: "text" as const, text }))] };
  };
}

function stillRunning({ id, after, waiting }: NonNullable<Ran["handed"]>): string {
  const why = waiting ? "a message is waiting for you" : "so you stay reachable";
  return `[Still running after ${after}, as ${id}: ${why}. Its result comes to you as a message when it ends: don't wait for it, poll it or run it again. If what's left needs it, end your turn. process_logs ${id} shows more, process_stop ${id} stops it.]`;
}

/** What pi and this helper set of a command's environment; the app has the rest, and the bot's key. */
function changed(env: NodeJS.ProcessEnv = {}): Record<string, string> {
  const own = Object.entries(env).filter(([name]) => name.startsWith("PI_") || name.toLowerCase() === "path");
  return Object.fromEntries(own.filter((entry): entry is [string, string] => entry[1] !== undefined));
}

/** Passes on the first `bytes` of the log, or all there is. */
async function read(log: string, onData: (data: Buffer) => void, bytes?: number) {
  if (!existsSync(log)) return;
  const end = bytes === undefined ? undefined : bytes - 1;
  for await (const chunk of createReadStream(log, { end })) onData(chunk as Buffer);
}
