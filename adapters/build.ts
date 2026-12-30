// Builds both adapters into one executable: bun build.ts <outfile>
//
// `.env` and `bunfig.toml` autoloading are off (both are on by default), as is
// reading `package.json`: an adapter starts in a repo's folder, and nothing
// there may run or configure it.
//
// Claude's adapter gets sdk.ts in place of Anthropic's Claude Agent SDK, none
// of which may end up in the executable.
import pin from "./claude-agent-sdk.json";

const [outfile] = process.argv.slice(2);
if (!outfile) throw new Error("bun build.ts <outfile>");

const at = (path: string) => `${import.meta.dir}/${path}`;
const adapter = await Bun.file(at("node_modules/@agentclientprotocol/claude-agent-acp/package.json")).json();
const wanted = adapter.dependencies[pin.package];
if (wanted !== pin.version)
  throw new Error(`Claude's adapter wants ${pin.package} ${wanted}: change claude-agent-sdk.json, which has ${pin.version}`);

/** What the adapter's files in the executable import from the SDK. */
const imported = new Set<string>();

const result = await Bun.build({
  entrypoints: [at("main.ts")],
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
      name: "claude-agent-sdk",
      setup(build) {
        build.onResolve({ filter: /^@anthropic-ai\// }, ({ path }) => {
          if (path !== pin.package) throw new Error(`Claude's adapter imports ${path}, which sdk.ts doesn't stand in for`);
          return { path: at("sdk.ts") };
        });
        build.onLoad({ filter: /[\\/]claude-agent-acp[\\/]dist[\\/].*\.js$/ }, async ({ path }) => {
          const contents = await Bun.file(path).text();
          const imports = [...contents.matchAll(/import\s*\{([^}]*)\}\s*from\s*["']@anthropic-ai\/claude-agent-sdk["']/g)];
          // Any other form (import *, import()) would hide the names it uses.
          if (imports.length !== [...contents.matchAll(/(from|import)[\s(]*["']@anthropic-ai\//g)].length)
            throw new Error(`${path} imports the SDK in a way build.ts can't read the names of`);
          for (const [, names] of imports)
            for (const name of names!.split(",")) if (name.trim()) imported.add(name.trim().split(/\s+as\s+/)[0]!);
          return { contents, loader: "js" };
        });
      },
    },
  ],
});
if (!result.success) throw new AggregateError(result.logs, "The adapters didn't build");

const { exports } = new Bun.Transpiler({ loader: "ts" }).scan(await Bun.file(at("sdk.ts")).text());
const [has, needs] = [exports.sort().join(" "), [...imported].sort().join(" ")];
if (has !== needs) throw new Error(`sdk.ts doesn't match what Claude's adapter imports.\nIt has:   ${has}\nIt needs: ${needs}`);
