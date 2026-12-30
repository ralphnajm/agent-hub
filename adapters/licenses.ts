// Writes NOTICES.md: the licences of what the adapters' executable holds.
// scripts/licenses.sh adds it to the app's notices.
//
//   bun licenses.ts            write it
//   bun licenses.ts --check    fail when it's out of date
import { Glob } from "bun";
import { dirname, join } from "node:path";

/** What the adapters depend on that isn't in the executable: Codex, and the empty package in the SDK's place. */
const LEFT_OUT = ["@openai/codex", "@anthropic-ai/claude-agent-sdk"];

const at = (path: string) => join(import.meta.dir, path);

/** What each text covers. */
const texts = new Map<string, Set<string>>();
for (const path of new Glob("node_modules/**/package.json").scanSync({ cwd: import.meta.dir })) {
  const folder = dirname(path);
  // A package's own file, rather than one inside it.
  if (!/(^|[\\/])node_modules[\\/](@[^\\/]+[\\/])?[^\\/]+$/.test(folder)) continue;
  const { name, version, license } = await Bun.file(at(path)).json();
  if (LEFT_OUT.includes(name)) continue;
  const own = [...new Glob("{licen[cs]e,LICEN[CS]E,Licen[cs]e,COPYING}*").scanSync({ cwd: at(folder) })].sort()[0];
  if (!own || !license) throw new Error(`${name} ${version} has no licence text`);
  const text = (await Bun.file(at(join(folder, own))).text())
    .replaceAll("\r\n", "\n")
    .replace(/[ \t]+$/gm, "")
    .trim();
  texts.set(text, (texts.get(text) ?? new Set()).add(`${name} ${version} (${license})`));
}

const packages = [...texts]
  .map(([text, of]) => ({ text, of: [...of].sort() }))
  .sort((a, b) => (a.of[0]! < b.of[0]! ? -1 : 1))
  .map(({ text, of }) => `${of.map((one) => `- ${one}`).join("\n")}\n\n\`\`\`\n${text}\n\`\`\``);
const notices = `## The adapters for Claude Code and Codex

\`agent-hub-acp\` lets Agent Hub talk to the installed Claude Code and Codex. It's built from
\`adapters/\` with [claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp),
[codex-acp](https://github.com/agentclientprotocol/codex-acp) and the packages below, into one executable
with [Bun](https://bun.sh), whose notice is above, with the Hub agent's helper. Anthropic's Claude Agent SDK, which Claude's adapter also needs, isn't in it.

${packages.join("\n\n")}
`;

const file = at("NOTICES.md");
if (process.argv.includes("--check")) {
  if ((await Bun.file(file).text().catch(() => "")) !== notices) {
    console.error("adapters/NOTICES.md is out of date. Run 'make licenses' and commit the result.");
    process.exit(1);
  }
} else {
  await Bun.write(file, notices);
}
