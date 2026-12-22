// Builds the helper into one executable: bun build.ts <outfile>
//
// `.env` and `bunfig.toml` autoloading are off (both are on by default): the
// helper starts in a repo's folder, and nothing there may run or configure it.
const [outfile] = process.argv.slice(2);
if (!outfile) throw new Error("bun build.ts <outfile>");

const modules = `${import.meta.dir}/node_modules`;
const wasm = await Bun.file(`${modules}/@silvia-odwyer/photon-node/photon_rs_bg.wasm`).bytes();

/** Lines of the packages that don't fit a single executable, or what Hub needs of them. */
const patches = [
  {
    // Claude Code's tool list is a script run by Bun (`BUN_BE_BUN`), which also
    // runs the preload of a repo's bunfig.toml. The helper gives the list instead.
    file: /pi-claude-code[\\/]src[\\/]claude-cli\.ts$/,
    from: 'args: [inertMcpPath, toolsPath], env: { BUN_BE_BUN: "1" }',
    to: 'args: ["--inert-mcp", toolsPath]',
  },
  {
    // In the helper's process group, so what ends a killed helper ends `claude` too.
    file: /pi-claude-code[\\/]src[\\/]claude-cli\.ts$/,
    from: 'detached: process.platform !== "win32",',
    to: "detached: false,",
    times: 2,
  },
  {
    // What Claude says of the plan is otherwise lost with a request that fails.
    file: /pi-claude-code[\\/]src[\\/]claude-cli\.ts$/,
    from: "rateLimit = event.rate_limit_info;",
    to: "{ rateLimit = event.rate_limit_info; (globalThis as any).hubClaude?.rateLimit(rateLimit); }",
  },
  {
    file: /pi-claude-code[\\/]src[\\/]stream\.ts$/,
    from: "const response = await runClaudeRequest({",
    to: "(globalThis as any).hubClaude?.gate(); const response = await runClaudeRequest({",
  },
  {
    file: /pi-claude-code[\\/]src[\\/]stream\.ts$/,
    from: "output.errorMessage = normalizeError(error);",
    to: "output.errorMessage = (globalThis as any).hubClaude?.error(normalizeError(error)) ?? normalizeError(error);",
  },
  {
    // The guard's words are pi's: Hub has no variable that lifts it.
    file: /pi-claude-code[\\/]src[\\/]billing\.ts$/,
    from: "Pi stopped so further requests are not charged.",
    to: "Hub stopped, and starts no further Claude turn until the limit resets.",
  },
  {
    file: /pi-claude-code[\\/]src[\\/]billing\.ts$/,
    from: " To allow usage credits, set ${ALLOW_USAGE_CREDITS_ENV}=1.",
    to: "",
  },
  {
    file: /pi-claude-code[\\/]src[\\/]billing\.ts$/,
    from: "Pi will not retry it.",
    to: "Hub won't retry it.",
  },
  {
    // The image library reads its code from the build machine's folder, or from the repo's.
    file: /photon-node[\\/]photon_rs\.js$/,
    from: "const bytes = require('fs').readFileSync(path);",
    to: `const bytes = Buffer.from("${wasm.toBase64()}", "base64");`,
  },
].map((patch) => ({ times: 1, ...patch, done: 0 }));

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
        build.onLoad({ filter: /(pi-claude-code[\\/]src[\\/][\w-]+\.ts|photon_rs\.js)$/ }, async ({ path }) => {
          let contents = await Bun.file(path).text();
          for (const patch of patches.filter((patch) => patch.file.test(path))) {
            contents = contents.replaceAll(patch.from, () => {
              patch.done += 1;
              return patch.to;
            });
          }
          return { contents, loader: path.endsWith(".ts") ? "ts" : "js" };
        });
      },
    },
  ],
});
if (!result.success) throw new AggregateError(result.logs, "The helper didn't build");
for (const { from, times, done } of patches) {
  if (done !== times) throw new Error(`A package changed: replaced ${done} times instead of ${times}: ${from}`);
}
export {};
