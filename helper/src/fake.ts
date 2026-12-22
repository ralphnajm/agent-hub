// A model that isn't one, for the checks: the real helper, pi and its tools
// run, and no request leaves the machine. On only with AGENT_HUB_PI_FAKE_MODEL
// set. A word in the last message picks what it does, as in
// scripts/fake-claude.py; anything else is answered with "OK: <message>".
import type { Message } from "@earendil-works/pi-ai";
import {
  type FauxContentBlock,
  fauxAssistantMessage,
  fauxProvider,
  fauxText,
  fauxThinking,
  fauxToolCall,
} from "@earendil-works/pi-ai/providers/faux";

export const FAKE_MODEL = "AGENT_HUB_PI_FAKE_MODEL";
const PROVIDER = "fake";

function text(message: Message): string {
  if (typeof message.content === "string") return message.content;
  return message.content.map((block) => (block.type === "text" ? block.text : "")).join("");
}

export function fakeProvider() {
  const faux = fauxProvider({
    provider: PROVIDER,
    models: [{ id: "echo", name: "Echo", reasoning: true, contextWindow: 200_000 }],
    tokensPerSecond: 2000,
  });
  const answer = (messages: readonly Message[], tools: string[]) => {
    const last = messages.at(-1)!;
    const asked = messages.filter((message) => message.role === "user").map(text);
    const said = asked.at(-1) ?? "";
    // The tool the message asked for has run: say what came of it.
    if (last.role === "toolResult") return fauxAssistantMessage(`Done: ${text(last).trim()}`);
    const use = (name: string, args: Record<string, string>, ...before: FauxContentBlock[]) =>
      fauxAssistantMessage([...before, fauxToolCall(name, args)], { stopReason: "toolUse" });
    const command = /`(.+)`/.exec(said)?.[1];
    if (command) return use("bash", { command });
    const file = /^read (\S+)$/.exec(said)?.[1];
    if (file) return use("read", { path: file });
    if (said.includes("search")) return use("grep", { pattern: "demo", path: "." });
    if (said.includes("find")) return use("find", { pattern: "*.md", path: "." });
    if (said.includes("slow")) return use("bash", { command: "sleep 3; echo slept" }, fauxText("One moment."));
    const own = tools.find((name) => name.startsWith("mcp__"));
    if (said.includes("app tool") && own) return use(own, { asked: said });
    if (said.includes("fail")) return fauxAssistantMessage([], { stopReason: "error", errorMessage: "The fake model failed" });
    if (said.includes("think")) return fauxAssistantMessage([fauxThinking("Let me think."), fauxText("I thought.")]);
    if (said.includes("what did I say")) return fauxAssistantMessage(`You said: ${asked.slice(0, -1).join(", ")}`);
    return fauxAssistantMessage(`OK: ${said}`);
  };
  // Each request is answered from its own context, so no script runs out.
  const next = () =>
    faux.setResponses([
      (context) => {
        next();
        const added = context.messages.flatMap((message) => (message.role === "system" ? (message.toolsAdded ?? []) : []));
        return answer(
          context.messages.filter((message) => message.role !== "system"),
          added.map((tool) => tool.name),
        );
      },
    ]);
  next();
  return faux.provider;
}
