// What a turn knows of the repo and the user's own folder, as the model is sent it.
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { withImports } from "../src/instructions.ts";
import { ask, folder } from "./helper.ts";

function write(root: string, files: Record<string, string>) {
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
}

const skill = (name: string, description: string) => `---\nname: ${name}\ndescription: ${description}\n---\nDo it.\n`;

/** The system prompt of a first turn in `cwd`. */
async function prompt(dir: string, cwd = dir): Promise<string> {
  const log = join(dir, "requests.jsonl");
  await ask(cwd, "hello", {}, { AGENT_HUB_PI_FAKE_LOG: log, HOME: join(dir, "home") });
  const { messages } = JSON.parse(readFileSync(log, "utf8").trim().split("\n").at(-1)!);
  return Object.values(messages[0].sections as Record<string, string>).join("\n");
}

test("a repo's instructions come with what they import", async () => {
  using dir = folder();
  write(dir.path, {
    ".git/HEAD": "",
    "CLAUDE.md": "Rule one.\n@docs/style.md\n",
    "docs/style.md": "Rule two. See @more.md.",
    "docs/more.md": "Rule three. @../CLAUDE.md",
  });
  const said = await prompt(dir.path);
  const at = ["Rule one.", "Rule two.", "Rule three."].map((rule) => said.indexOf(rule));
  expect(at.every((place, index) => place > (at[index - 1] ?? -1))).toBe(true);
  expect(said.split("Rule one.")).toHaveLength(2);
  expect(said).toContain(`<project_instructions path="${join(dir.path, "docs/more.md")}">`);
});

test("AGENTS.md is read before CLAUDE.md, and a worktree's instead of its main checkout's", async () => {
  using dir = folder();
  const git = (...args: string[]) =>
    expect(Bun.spawnSync(["git", "-C", dir.path, "-c", "user.name=t", "-c", "user.email=t@t", ...args]).exitCode).toBe(0);
  write(dir.path, { "AGENTS.md": "Be kind.", "CLAUDE.md": "Not this one." });
  git("init", "-q");
  git("add", ".");
  git("-c", "commit.gpgsign=false", "commit", "-qm", "a");
  const tree = join(dir.path, ".agent-hub/worktrees/a");
  git("worktree", "add", "-q", tree);
  const said = await prompt(dir.path, tree);
  expect(said.split("Be kind.")).toHaveLength(2);
  expect(said).toContain(`path="${join(tree, "AGENTS.md")}"`);
  expect(said).not.toContain("Not this one.");
});

test("an import is followed only in the repo, outside code, and once", () => {
  using dir = folder();
  write(dir.path, {
    "secret.md": "s",
    "repo/.git/HEAD": "",
    "repo/a.md": "a",
    "repo/b c.md": "b",
    "repo/image.png": "\0",
    "repo/loop.md": "@loop.md @a.md",
  });
  symlinkSync(join(dir.path, "secret.md"), join(dir.path, "repo/link.md"));
  const content = [
    "`@a.md` me@a.md @user @image.png @../secret.md @link.md",
    `@${dir.path}/secret.md`,
    "```sh\n@a.md\n```",
    "(not a word: x@a.md) then @b\\ c.md, and @loop.md",
  ].join("\n");
  const found = withImports([{ path: join(dir.path, "repo/AGENTS.md"), content }].map((file) => {
    writeFileSync(file.path, content);
    return file;
  }));
  expect(found.slice(1).map((file) => file.path)).toEqual(["b c.md", "loop.md", "a.md"].map((name) => join(dir.path, "repo", name)));
});

test("skills come from the repo and the home folder, the repo's first, and nothing from .pi", async () => {
  using dir = folder();
  const repo = join(dir.path, "repo");
  write(dir.path, {
    "repo/.git/HEAD": "",
    "repo/.agents/skills/ship/SKILL.md": skill("ship", "Ships it here"),
    "repo/.claude/skills/lint/SKILL.md": skill("lint", "Lints it"),
    "home/.claude/skills/ship/SKILL.md": skill("ship", "Ships it anywhere"),
    "home/.agents/skills/plan/SKILL.md": skill("plan", "Plans it"),
    "repo/.pi/skills/no/SKILL.md": skill("no", "Never this"),
    "repo/.pi/APPEND_SYSTEM.md": "Never this",
    "repo/.pi/SYSTEM.md": "Never this",
    "repo/.pi/settings.json": '{"defaultTools": []}',
    "home/.pi/agent/AGENTS.md": "Never this",
    "repo/sub/a.txt": "",
  });
  const said = await prompt(dir.path, join(repo, "sub"));
  for (const known of ["Ships it here", "Lints it", "Plans it"]) expect(said).toContain(known);
  expect(said).toContain(join(repo, ".agents/skills/ship/SKILL.md"));
  for (const not of ["Ships it anywhere", "Never this"]) expect(said).not.toContain(not);
});
