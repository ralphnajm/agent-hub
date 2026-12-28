// What a turn knows of the repo and the user's own folder, as the model is sent it.
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { withImports, withSkill } from "../src/instructions.ts";
import { ask, folder, open, Turn } from "./helper.ts";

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

/** Where Claude Code keeps what it has on the repo at `path`. */
const noted = (path: string) => `home/.claude/projects/${realpathSync(path).replace(/[^a-zA-Z0-9]/g, "-")}/memory/MEMORY.md`;

test("the user's own CLAUDE.md comes before the repo's, with what it imports from the home folder", async () => {
  using dir = folder();
  write(dir.path, {
    "repo/.git/HEAD": "",
    "repo/AGENTS.md": "Rule of the repo.",
    "home/.claude/CLAUDE.md": "Rule of mine.\n@~/notes/style.md @../../secret.md",
    "home/notes/style.md": "Rule of style.",
    "secret.md": "Never this",
  });
  const said = await prompt(dir.path, join(dir.path, "repo"));
  const at = ["Rule of mine.", "Rule of style.", "Rule of the repo."].map((rule) => said.indexOf(rule));
  expect(at.every((place, index) => place > (at[index - 1] ?? -1))).toBe(true);
  expect(said).not.toContain("Never this");
  // Working on it, it's there once.
  write(dir.path, { "home/.claude/.git/HEAD": "" });
  expect((await prompt(dir.path, join(dir.path, "home/.claude"))).split("Rule of mine.")).toHaveLength(2);
});

test("Claude Code's notes on the repo are listed, also in its worktrees, and not for a bot", async () => {
  using dir = folder();
  const repo = join(dir.path, "my.repo");
  const git = (...args: string[]) =>
    expect(Bun.spawnSync(["git", "-C", repo, "-c", "user.name=t", "-c", "user.email=t@t", ...args]).exitCode).toBe(0);
  write(dir.path, { "my.repo/AGENTS.md": "Be kind.", "my.repo/sub/a.txt": "" });
  git("init", "-q");
  git("add", ".");
  git("-c", "commit.gpgsign=false", "commit", "-qm", "a");
  const tree = join(repo, ".agent-hub/worktrees/a");
  git("worktree", "add", "-q", tree);
  const index = `- [Tests](tests.md): run them\n${"- more\n".repeat(300)}- too far`;
  write(dir.path, { [noted(repo)]: index });
  for (const cwd of [repo, join(repo, "sub"), tree]) {
    const said = await prompt(dir.path, cwd);
    expect(said).toContain(`<project_instructions path="${join(dir.path, noted(repo))}">`);
    expect(said.indexOf("[Tests](tests.md)")).toBeGreaterThan(said.indexOf("Be kind."));
    expect(said).toContain("Don't change any");
    expect(said).not.toContain("too far");
  }
  expect(readFileSync(join(dir.path, noted(repo)), "utf8")).toBe(index);
  const log = join(dir.path, "bot.jsonl");
  const bot = { prompt: "You are Keeper.", handoff: { request: "Hand over.", threshold: 150_000 } };
  const env = { AGENT_HUB_PI_FAKE_LOG: log, HOME: join(dir.path, "home") };
  await ask(repo, "hello", { bot }, env);
  await ask(repo, "hello", {}, { ...env, CLAUDE_CODE_DISABLE_AUTO_MEMORY: "1" });
  expect(readFileSync(log, "utf8")).toContain("Be kind.");
  expect(readFileSync(log, "utf8")).not.toContain("tests.md");
});

test("a message that starts with a skill asks for it by name", async () => {
  const skills = [{ name: "ship", filePath: "/s/ship/SKILL.md" }, { name: "ship-it", filePath: "/s/ship-it/SKILL.md" }];
  const use = (name: string) => `Use the ${name} skill: read /s/${name}/SKILL.md and do what it says.`;
  expect(withSkill("/ship", skills)).toBe(use("ship"));
  expect(withSkill("/ship-it now\nplease", skills)).toBe(`${use("ship-it")}\n\nnow\nplease`);
  for (const other of ["/shipping", "/home/me/a.txt", "do /ship", "ship"]) expect(withSkill(other, skills)).toBe(other);

  // One the model isn't told of by itself, in a turn and sent into it.
  using dir = folder();
  write(dir.path, { ".git/HEAD": "", ".claude/skills/quiet/SKILL.md": "---\nname: quiet\ndescription: Hush\ndisable-model-invocation: true\n---\n" });
  const file = join(dir.path, ".claude/skills/quiet/SKILL.md");
  const turn = new Turn(dir.path);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: "/quiet down" });
  await turn.until("settled");
  expect(turn.text()).toContain(`Use the quiet skill: read ${file} and do what it says.`);
});
