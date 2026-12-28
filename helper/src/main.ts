// Agent Hub's agent: one process per turn, started by the app (crates/ar-pi).
//
// The same executable is also the tool list Claude Code reads during a Claude
// turn (`--inert-mcp`). It must never run as Bun itself (`BUN_BE_BUN`), which
// executes the `bunfig.toml` preload of the folder it starts in: a repo's.
// pi reads its version from a file beside it, which a single executable has none of.
import { version } from "../node_modules/@earendil-works/pi-coding-agent/package.json";
import { refusal } from "./environment.ts";

const [mode] = process.argv.slice(2);
if (mode === "--inert-mcp") {
  process.argv.splice(2, 1);
  await import("@earendil-works/pi-claude-code/src/inert-mcp.mjs");
} else if (mode === "--read-page") {
  // One page for a turn's `read_page`, which kills this at its time limit.
  await (await import("./page.ts")).main();
  process.exit(0);
} else if (mode === "--version") {
  console.log(`${version} (pi)`);
} else if (mode === "--sign-in" || mode === "--refresh" || mode === "--usage" || mode === "--reset" || mode === "--title") {
  const account = await import("./account.ts");
  try {
    if (mode === "--sign-in") await account.signIn(process.argv[3]);
    else if (mode === "--refresh") await account.refresh();
    else if (mode === "--usage") await account.usage();
    else if (mode === "--reset") await account.reset();
    else await account.title();
  } catch (error) {
    console.error(account.safe(error));
    process.exit(1);
  }
  await new Promise<void>((resolve) => process.stdout.write("", () => resolve()));
  process.exit(0);
} else {
  const refused = refusal(process.env);
  if (refused) {
    console.error(refused);
    process.exit(1);
  }
  const { models, run } = await import("./turn.ts");
  // `--models openai-codex claude-code`: with the plans' own, of those signed in.
  if (mode === "--models") {
    const plans = process.argv.slice(3);
    console.log(JSON.stringify(await models(plans.includes("openai-codex"), plans.includes("claude-code"))));
  }
  else await run();
  // Whatever pi still waits for, the turn is over.
  process.exit(0);
}
