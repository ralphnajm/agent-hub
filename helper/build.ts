// Builds the helper into one executable: bun build.ts <outfile>
//
// `.env` and `bunfig.toml` autoloading are off (both are on by default): the
// helper starts in a repo's folder, and nothing there may run or configure it.
const [outfile] = process.argv.slice(2);
if (!outfile) throw new Error("bun build.ts <outfile>");

const modules = `${import.meta.dir}/node_modules`;
const wasm = await Bun.file(`${modules}/@silvia-odwyer/photon-node/photon_rs_bg.wasm`).bytes();

/** Lines of the packages that expect files beside them, which a single executable has none of. */
const patches = [
  {
    // Claude Code's tool list is a script run by Bun (`BUN_BE_BUN`), which also
    // runs the preload of a repo's bunfig.toml. The helper gives the list instead.
    file: /pi-claude-code[\\/]src[\\/]claude-cli\.ts$/,
    from: 'args: [inertMcpPath, toolsPath], env: { BUN_BE_BUN: "1" }',
    to: 'args: ["--inert-mcp", toolsPath]',
    done: 0,
  },
  {
    // The image library reads its code from the build machine's folder, or from the repo's.
    file: /photon-node[\\/]photon_rs\.js$/,
    from: "const bytes = require('fs').readFileSync(path);",
    to: `const bytes = Buffer.from("${wasm.toBase64()}", "base64");`,
    done: 0,
  },
];

const result = await Bun.build({
  entrypoints: [`${import.meta.dir}/src/main.ts`],
  bytecode: true,
  format: "esm",
  minify: true,
  compile: {
    outfile,
    autoloadDotenv: false,
    autoloadBunfig: false,
    autoloadTsconfig: false,
    autoloadPackageJson: false,
  },
  plugins: [
    {
      name: "files-in-the-executable",
      setup(build) {
        for (const patch of patches) {
          build.onLoad({ filter: patch.file }, async ({ path }) => {
            const contents = (await Bun.file(path).text()).replaceAll(patch.from, () => {
              patch.done += 1;
              return patch.to;
            });
            return { contents, loader: path.endsWith(".ts") ? "ts" : "js" };
          });
        }
      },
    },
  ],
});
if (!result.success) throw new AggregateError(result.logs, "The helper didn't build");
for (const { from, done } of patches) {
  if (done !== 1) throw new Error(`A package changed: replaced ${done} times instead of once: ${from}`);
}
export {};
