// Writes NOTICES.md: the licences of what the helper's executable holds and of
// the tools beside it. scripts/licenses.sh adds it to the app's notices.
//
//   bun licenses.ts            write it
//   bun licenses.ts --check    fail when it's out of date
import { Glob } from "bun";
import { dirname, join } from "node:path";

/** For building and checking only, so not in the executable. */
const BUILD_ONLY = /^(typescript|bun-types|@types\/.*)$/;
/** Where the text is for a package that comes without its own. */
const ELSEWHERE: [RegExp, string][] = [
  [/^@earendil-works\/pi-/, "licenses/pi.txt"],
  [/^@aws-sdk\//, "node_modules/@aws-sdk/core/LICENSE"],
  [/^proxy-agent-negotiate$/, "node_modules/https-proxy-agent/LICENSE"],
  [/^data-uri-to-buffer$/, "node_modules/data-uri-to-buffer/README.md"],
];

const at = (path: string) => join(import.meta.dir, path);
const read = async (path: string) =>
  (await Bun.file(at(path)).text())
    .replaceAll("\r\n", "\n")
    .replace(/[ \t]+$/gm, "")
    .trim();

/** What each text covers. */
const texts = new Map<string, Set<string>>();
for (const path of new Glob("node_modules/**/package.json").scanSync({ cwd: import.meta.dir })) {
  const folder = dirname(path);
  // A package's own file, rather than one inside it.
  if (!/(^|[\\/])node_modules[\\/](@[^\\/]+[\\/])?[^\\/]+$/.test(folder)) continue;
  const { name, version, license } = await Bun.file(at(path)).json();
  if (BUILD_ONLY.test(name)) continue;
  const own = [...new Glob("{licen[cs]e,LICEN[CS]E,Licen[cs]e,COPYING}*").scanSync({ cwd: at(folder) })].sort()[0];
  const file = own ? join(folder, own) : ELSEWHERE.find(([packages]) => packages.test(name))?.[1];
  if (!file || !license) throw new Error(`${name} ${version} has no licence text: say where it is in licenses.ts`);
  let text = await read(file);
  if (file.endsWith("README.md")) text = text.slice(text.indexOf("(The MIT License)")).split("\n[")[0]!.trim();
  texts.set(text, (texts.get(text) ?? new Set()).add(`${name} ${version} (${license})`));
}

// PDF.js and the decoders that unpdf holds, built into it rather than packages of their own.
const bundled = "node_modules/unpdf/dist/licenses";
for (const name of [...new Glob("LICENSE_*").scanSync({ cwd: at(bundled) })].sort()) {
  const of = `${name.slice("LICENSE_".length).replaceAll("_", " ")}, inside unpdf`;
  const text = await read(join(bundled, name));
  texts.set(text, (texts.get(text) ?? new Set()).add(of));
}

const fence = (text: string) => `\`\`\`\n${text}\n\`\`\``;
const packages = [...texts]
  .map(([text, of]) => ({ text, of: [...of].sort() }))
  .sort((a, b) => (a.of[0]! < b.of[0]! ? -1 : 1))
  .map(({ text, of }) => `${of.map((one) => `- ${one}`).join("\n")}\n\n${fence(text)}`);
const bun = (await read("licenses/bun.md")).replace(/^#/gm, "###");
const notices = `## The Hub agent's helper

\`agent-hub-pi\` runs Agent Hub's own agent. It's built from \`helper/\` with
[pi](https://github.com/earendil-works/pi) and the packages below, into one
executable with [Bun](https://bun.sh).

### ripgrep

[ripgrep](https://github.com/BurntSushi/ripgrep) goes beside the helper as \`rg\`, under the MIT license:

${fence(await read("licenses/ripgrep.txt"))}

### fd

[fd](https://github.com/sharkdp/fd) goes beside the helper as \`fd\`, under the MIT license:

${fence(await read("licenses/fd.txt"))}

### Bun

${bun}

### Packages

${packages.join("\n\n")}
`;

const file = at("NOTICES.md");
if (process.argv.includes("--check")) {
  if ((await Bun.file(file).text().catch(() => "")) !== notices) {
    console.error("helper/NOTICES.md is out of date. Run 'make licenses' and commit the result.");
    process.exit(1);
  }
} else {
  await Bun.write(file, notices);
}
