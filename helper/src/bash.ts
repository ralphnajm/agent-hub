// pi's `bash`, as a turn here needs it. A turn is this process's whole life: a
// command that should outlive it is the app's to run (`background: true`), and
// what another leaves behind ends with the turn.
import { readFileSync, rmSync } from "node:fs";
import {
  type BashSpawnHook,
  createBashToolDefinition,
  getShellConfig,
  type ToolDefinition,
} from "@earendil-works/pi-coding-agent";

/** The file the app reads the commands' process groups from. */
export const COMMANDS = "AGENT_HUB_COMMANDS";
/** The app's call that runs a command in the background: no tool the model is told of. */
export const BACKGROUND = "bash_background";

const DESCRIPTION =
  "With `background: true`, for what ends but should outlive your turn (a long build or test run), Agent Hub runs the command and the call returns at once: you're told when it ends, with its last lines, and `process_logs` and `process_stop` take its id. It has no timeout. For what runs until stopped (a dev server, a watcher) use `process_start` instead. A command left running with `&` ends with your turn.";
const LEFT_RUNNING =
  "[This command left something running, which ends with your turn. To keep it going, run it with `background: true` instead of `&`.]";

type Execute = ToolDefinition["execute"];

/** `inBackground` asks the app to run a command, and answers with what it said. */
export function bash(cwd: string, inBackground: Execute): ToolDefinition {
  const plain = createBashToolDefinition(cwd) as ToolDefinition;
  // Windows has no process groups.
  const file = process.platform === "win32" ? undefined : process.env[COMMANDS];
  let calls = 0;
  const parameters = plain.parameters as unknown as { properties: Record<string, unknown> };
  const background = { type: "boolean", description: "Run it in the background, past your turn" };
  return {
    ...plain,
    description: `${plain.description} ${DESCRIPTION}`,
    parameters: { ...parameters, properties: { ...parameters.properties, background } } as ToolDefinition["parameters"],
    execute: async (id, args, signal, onUpdate, ctx) => {
      const { background, ...rest } = args as { command: string; timeout?: number; background?: boolean };
      if (background) {
        const config = getShellConfig();
        // Where the shell takes the command another way (old WSL), the app's own runs it.
        const shell = config.commandTransport === "env" ? [] : [config.shell, ...config.args];
        return inBackground(id, { command: rest.command, shell }, signal, onUpdate, ctx);
      }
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
