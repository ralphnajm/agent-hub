// What a Claude turn starts, against a stand-in for Claude Code: no model runs.
import { expect, test } from "bun:test";
import { chmodSync, existsSync, readFileSync, writeFileSync } from "node:fs";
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
  const turn = new Turn(dir.path, { PI_CLAUDE_CODE_COMMAND: claude, LISTED: listed });
  turn.send(open(dir.path, { model: "claude-code/claude-sonnet-5" }));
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
