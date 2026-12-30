// Anthropic's Claude Agent SDK as Claude's adapter imports it, loaded from the folder that
// AGENT_HUB_CLAUDE_SDK names. None of its code is in the program: its terms don't say that it may
// be. README.md has what the app and this file agree on.
import { readFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import pin from "./claude-agent-sdk.json";

/** The exit code that says the SDK has to be fetched (again). */
const NO_SDK = 78;

function refuse(why: string): never {
  console.error(`agent-hub-acp: Claude's adapter needs ${pin.package} ${pin.version}: ${why}`);
  process.exit(NO_SDK);
}

const folder = process.env.AGENT_HUB_CLAUDE_SDK;
if (!folder) refuse("AGENT_HUB_CLAUDE_SDK doesn't name its folder");
// Any other would be looked for in the user's repo, where the adapter starts.
if (!isAbsolute(folder)) refuse(`AGENT_HUB_CLAUDE_SDK isn't an absolute path: ${folder}`);

let found: { name?: string; version?: string };
try {
  found = JSON.parse(readFileSync(join(folder, "package.json"), "utf8"));
} catch {
  refuse(`it isn't in ${folder}`);
}
if (found.name !== pin.package || found.version !== pin.version)
  refuse(`${folder} has ${found.name} ${found.version}`);

let sdk: Record<string, any>;
try {
  sdk = await import(join(folder, "sdk.mjs"));
} catch (error) {
  refuse(`${folder} doesn't load: ${error}`);
}
const from = (name: string) => sdk[name] ?? refuse(`${folder} has no ${name}`);

// What the adapter imports, no more and no less: build.ts compares.
export const deleteSession = from("deleteSession");
export const filterEscalatingDefaultMode = from("filterEscalatingDefaultMode");
export const forkSession = from("forkSession");
export const getSessionInfo = from("getSessionInfo");
export const getSessionMessages = from("getSessionMessages");
export const getSubagentMessages = from("getSubagentMessages");
export const importSessionToStore = from("importSessionToStore");
export const listSessions = from("listSessions");
export const matchDeniedModels = from("matchDeniedModels");
export const query = from("query");
export const resolveSettings = from("resolveSettings");
export const USAGE_LIMIT_ERROR_PREFIXES = from("USAGE_LIMIT_ERROR_PREFIXES");
