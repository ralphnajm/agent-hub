// The helper's own environment. The app starts it without these variables;
// this is the second lock on the same door.
import { existsSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";

/** Would send the user's Claude sign-in, or its traffic, somewhere else. */
const REFUSED = ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"];

export function refusal(env: Record<string, string | undefined>): string | undefined {
  const set = REFUSED.filter((name) => env[name]);
  return set.length > 0 ? `Hub doesn't run with ${set.join(" or ")} set` : undefined;
}

/** Leaves pi only the settings given here, whatever the user's shell has set. */
export function prepare(env: Record<string, string | undefined>, agentDir: string) {
  const claude = env.PI_CLAUDE_CODE_COMMAND;
  for (const name of Object.keys(env)) if (name.startsWith("PI_")) delete env[name];
  if (claude) env.PI_CLAUDE_CODE_COMMAND = claude;
  env.PI_OFFLINE = "1";
  env.PI_CODING_AGENT_DIR = agentDir;
  // The bundled rg and fd, which pi would otherwise download.
  const tools = join(dirname(process.execPath), "../libexec/agent-hub");
  if (existsSync(tools)) {
    const path = Object.keys(env).find((name) => name.toLowerCase() === "path") ?? "PATH";
    env[path] = [tools, env[path]].filter(Boolean).join(delimiter);
  }
}
