// The user's and the repo's instructions, Claude Code's notes on the repo, and
// the skills. pi finds the AGENTS.md (else CLAUDE.md) of the folder and of
// those above it, but doesn't follow the imports in them.
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";

export interface Instructions {
  path: string;
  content: string;
}

/** How many files deep an import is followed, as in Claude Code. */
const DEPTH = 5;
/** Where the agents share their skills: a repo's, then the user's. */
const SKILLS = [".agents/skills", ".claude/skills"];

/** How much of a memory index is read, as in Claude Code. */
const MEMORY = { lines: 200, characters: 25_000 };
const ABOUT_MEMORY =
  "Claude Code's own notes on this repo, from its sessions here: an index of files in the same folder. Read one when " +
  "it bears on your work, and check what it says, which may be out of date. Don't change any: they're Claude Code's.";

/** Claude Code's folder of the user's. */
const claudeFolder = () => process.env.CLAUDE_CONFIG_DIR || join(homedir(), ".claude");

/**
 * What a turn in `cwd` is told: the user's `~/.claude/CLAUDE.md`, the repo's
 * `files` as pi found them, and Claude Code's memory of the repo, unless the
 * turn is a `bot`'s own, which has a memory of its own.
 */
export function instructions(cwd: string, files: Instructions[], bot: boolean): Instructions[] {
  const user = text(join(claudeFolder(), "CLAUDE.md"));
  const known = user && files.some((file) => realpathSync(file.path) === realpathSync(user.path));
  const memory = bot ? undefined : repoMemory(cwd);
  return [...withImports(user && !known ? [user, ...files] : files), ...(memory ? [memory] : [])];
}

/** The index of what Claude Code noted about the repo of `cwd`, kept under its main checkout's path. Never written. */
function repoMemory(cwd: string): Instructions | undefined {
  if (/^(1|true|yes|on)$/i.test(process.env.CLAUDE_CODE_DISABLE_AUTO_MEMORY ?? "")) return undefined;
  const name = realpathSync(mainCheckout(cwd)).replace(/[^a-zA-Z0-9]/g, "-");
  const index = text(join(claudeFolder(), "projects", name, "memory/MEMORY.md"));
  if (!index?.content.trim()) return undefined;
  const kept = index.content.split("\n").slice(0, MEMORY.lines).join("\n").slice(0, MEMORY.characters);
  return { path: index.path, content: `${ABOUT_MEMORY}\n\n${kept}` };
}

/** The folder of the repo `cwd` is in: for a worktree, that of its main checkout. */
function mainCheckout(cwd: string): string {
  const top = repoOf(cwd);
  if (!top) return cwd;
  // A worktree's `.git` is a file that names its own folder in the main checkout's.
  const own = /^gitdir: (.+)$/m.exec(text(join(top, ".git"))?.content ?? "")?.[1];
  const common = own && text(join(resolve(top, own), "commondir"))?.content.trim();
  const git = common && resolve(top, own, common);
  return git && basename(git) === ".git" ? dirname(git) : top;
}

/** The text file at `path`, if there's one. */
function text(path: string): Instructions | undefined {
  try {
    return { path, content: readFileSync(path, "utf8") };
  } catch {
    return undefined;
  }
}

/**
 * What the model is asked when `message` starts with a skill, as `/name`: to
 * use it, by its name and file. The rest of the message follows.
 */
export function withSkill(message: string, skills: { name: string; filePath: string }[]): string {
  const rest = (name: string) => message.slice(name.length + 1);
  const skill = skills.find(({ name }) => message.startsWith(`/${name}`) && /^(\s|$)/.test(rest(name)));
  if (!skill) return message;
  const asked = `Use the ${skill.name} skill: read ${skill.filePath} and do what it says.`;
  return [asked, rest(skill.name).trim()].filter(Boolean).join("\n\n");
}

/**
 * `files`, each followed by those it imports with `@path`, and those they
 * import. A file comes once. An import is only followed within the repo of the
 * file that has it (or its folder, outside a repo): what a repo's text names
 * elsewhere, such as a key in the home folder, isn't sent to the model unasked.
 * The user's own file imports from anywhere in the home folder.
 */
export function withImports(files: Instructions[]): Instructions[] {
  const seen = new Set(files.map((file) => realpathSync(file.path)));
  const follow = (file: Instructions, root: string, depth: number): Instructions[] => {
    if (depth === 0) return [file];
    const found = imports(file.content).flatMap((path) => {
      const imported = read(resolve(dirname(file.path), path.replace(/^~(?=\/)/, homedir())), root);
      if (!imported || seen.has(imported.real)) return [];
      seen.add(imported.real);
      return follow(imported, root, depth - 1);
    });
    return [file, ...found];
  };
  const root = (file: Instructions) => {
    const folder = dirname(file.path);
    const users = folder === claudeFolder() && basename(file.path) === "CLAUDE.md";
    return realpathSync(users && inside(homedir(), folder) ? homedir() : (repoOf(folder) ?? folder));
  };
  return files.flatMap((file) => follow(file, root(file), DEPTH));
}

/** The skills folders there are, for a turn in `cwd`; the first skill of a name is the one used. */
export function skillFolders(cwd: string): string[] {
  const folders = [repoOf(cwd) ?? cwd, homedir()].flatMap((root) => SKILLS.map((skills) => join(root, skills)));
  return folders.filter((folder) => existsSync(folder));
}

/** Whether `path` is `root` or under it. */
function inside(root: string, path: string): boolean {
  const within = relative(root, path);
  return !within.startsWith("..") && !isAbsolute(within);
}

/** The top of the checkout `folder` is in. */
function repoOf(folder: string): string | undefined {
  for (let at = folder; ; at = dirname(at)) {
    if (existsSync(join(at, ".git"))) return at;
    if (dirname(at) === at) return undefined;
  }
}

/** The paths `text` imports: `@path` at the start of a word, outside code. */
function imports(text: string): string[] {
  const prose = text
    .replace(/^ {0,3}(`{3,}|~{3,}).*\n(?:.*\n)*?(?: {0,3}\1[`~]*[ \t]*(?:\n|$)|(?![^]))/gm, "\n")
    .replace(/(`+)(?!`)[^]*?[^`]\1(?!`)/g, " ");
  return [...prose.matchAll(/(?<=^|\s)@((?:[^\s\\]|\\ )+)/g)].map((match) => match[1]!.replaceAll("\\ ", " "));
}

/** The text file at `path`, if it's within `root`; a sentence's punctuation after it isn't part of its name. */
function read(path: string, root: string): (Instructions & { real: string }) | undefined {
  for (const name of new Set([path, path.replace(/[.,;:!?)\]]+$/, "")])) {
    try {
      const real = realpathSync(name);
      if (!inside(root, real) || !statSync(real).isFile()) continue;
      const content = readFileSync(real, "utf8");
      if (!content.includes("\0")) return { path: name, content, real };
    } catch {
      // Not a file: a mention, or a package's name.
    }
  }
}
