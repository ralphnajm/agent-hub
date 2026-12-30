// The ACP adapters of Claude Code and Codex in one program: agent-hub-acp <claude|codex> [arguments]
//
// Each adapter reads its arguments as when it runs alone, so the agent's name is taken out
// first. Only the adapter asked for is loaded.
const [agent] = process.argv.splice(2, 1);
switch (agent) {
  case "claude":
    // First, so that nothing of the adapter runs without it.
    await import("./sdk.ts");
    // By its path: the package doesn't export its program.
    await import("./node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js");
    break;
  case "codex":
    await import("./node_modules/@agentclientprotocol/codex-acp/dist/index.js");
    break;
  default:
    console.error("agent-hub-acp <claude|codex>");
    process.exit(2);
}
export {};
