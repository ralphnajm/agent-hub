// The repo's instructions and skills. pi finds the AGENTS.md (else CLAUDE.md)
// of the folder and of those above it, but doesn't follow the imports in them.
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";

export interface Instructions {
  path: string;
  content: string;
}

/** How many files deep an import is followed, as in Claude Code. */
const DEPTH = 5;
/** Where the agents share their skills: a repo's, then the user's. */
const SKILLS = [".agents/skills", ".claude/skills"];

/**
 * `files`, each followed by those it imports with `@path`, and those they
 * import. A file comes once. An import is only followed within the repo of the
 * file that has it (or its folder, outside a repo): what a repo's text names
 * elsewhere, such as a key in the home folder, isn't sent to the model unasked.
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
  return files.flatMap((file) => follow(file, realpathSync(repoOf(dirname(file.path)) ?? dirname(file.path)), DEPTH));
}

/** The skills folders there are, for a turn in `cwd`; the first skill of a name is the one used. */
export function skillFolders(cwd: string): string[] {
  const folders = [repoOf(cwd) ?? cwd, homedir()].flatMap((root) => SKILLS.map((skills) => join(root, skills)));
  return folders.filter((folder) => existsSync(folder));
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
      const within = relative(root, real);
      if (within.startsWith("..") || isAbsolute(within) || !statSync(real).isFile()) continue;
      const content = readFileSync(real, "utf8");
      if (!content.includes("\0")) return { path: name, content, real };
    } catch {
      // Not a file: a mention, or a package's name.
    }
  }
}
