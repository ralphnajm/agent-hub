// A model that isn't one, for the checks: the real helper, pi and its tools
// run, and no request leaves the machine. On only with AGENT_HUB_PI_FAKE_MODEL
// set. A word in the last message picks what it does, as in
// scripts/fake-claude.py; anything else is answered with "OK: <message>".
// Each request is added to the file AGENT_HUB_PI_FAKE_LOG names, if it's set:
// the messages as a real provider would be sent them.
import { appendFileSync, existsSync } from "node:fs";
import type { JsonObject, Message } from "@earendil-works/pi-ai";
import { transformMessages } from "@earendil-works/pi-ai/api/transform-messages";
import {
  type FauxContentBlock,
  fauxAssistantMessage,
  fauxProvider,
  fauxText,
  fauxThinking,
  fauxToolCall,
} from "@earendil-works/pi-ai/providers/faux";

export const FAKE_MODEL = "AGENT_HUB_PI_FAKE_MODEL";
const FAKE_LOG = "AGENT_HUB_PI_FAKE_LOG";
const PROVIDER = "fake";
/** The most of a message a reply repeats. */
const REPEATED = 2000;
/** What the app's messages to a ticket's planner say: the first one, and those after a version. */
const PLANNER = /^Plan for |(was sent back by|whose plan waits on them|is in Planning again)[\s\S]*task_plan/;

function text(message: Message): string {
  if (typeof message.content === "string") return message.content;
  return message.content.map((block) => (block.type === "text" ? block.text : "")).join("");
}

export function fakeProvider() {
  const faux = fauxProvider({
    // The same in every process, as a real one's is: another's reasoning isn't sent back.
    api: PROVIDER,
    provider: PROVIDER,
    models: [
      { id: "echo", name: "Echo", reasoning: true, contextWindow: 200_000 },
      // What Echo still has room for makes this one summarize first.
      { id: "small", name: "Small", contextWindow: 40_000 },
    ],
    tokensPerSecond: 2000,
  });
  let flaked = false;
  const answer = async (messages: readonly Message[], tools: string[]) => {
    const last = messages.at(-1)!;
    const asked = messages.filter((message) => message.role === "user").map(text);
    const said = asked.at(-1) ?? "";
    // pi asks for a summary of the conversation, given as text.
    if (/^(<conversation>|# Conversation)/.test(said)) {
      if (said.includes("take your time")) await Bun.sleep(3000);
      return fauxAssistantMessage("Summary: it went well.");
    }
    // The tool the message asked for has run: say what came of it.
    if (last.role === "toolResult") return fauxAssistantMessage(`Done: ${text(last).trim()}`);
    const use = (name: string, args: JsonObject, ...before: FauxContentBlock[]) =>
      fauxAssistantMessage([...before, fauxToolCall(name, args)], { stopReason: "toolUse" });
    // A ticket's planner: a version for each such message of the conversation it was given.
    if (PLANNER.test(said)) {
      const id = /\bAH-\d+\b/.exec(said)?.[0] ?? "AH-?";
      const plan = `Plan v${asked.filter((one) => PLANNER.test(one)).length} of ${id}\n\n1. Read the README`;
      return use("mcp__agent-hub__task_plan", { id, plan });
    }
    // Any tool, as `call <name> <JSON arguments>`.
    const [, name, args] = /^call (\S+)(?: (.+))?$/.exec(said) ?? [];
    if (name) return use(name, JSON.parse(args ?? "{}"));
    // Several in one reply, as `calls [[<name>, <arguments>], …]`.
    const several = /^calls (.+)$/.exec(said)?.[1];
    if (several) {
      const calls = (JSON.parse(several) as [string, JsonObject][]).map(([name, args]) => fauxToolCall(name, args));
      return fauxAssistantMessage(calls, { stopReason: "toolUse" });
    }
    // What the app says of a command that ended quotes it: nothing to run.
    if (/Your (background )?command p\d+ ended/.test(said)) return fauxAssistantMessage(`OK: ${said.slice(0, REPEATED)}`);
    const command = /`(.+)`/.exec(said)?.[1];
    if (command) return use("bash", { command });
    const file = /^read (\S+)$/.exec(said)?.[1];
    if (file) return use("read", { path: file });
    if (said.includes("search")) return use("grep", { pattern: "demo", path: "." });
    if (said.includes("find")) return use("find", { pattern: "*.md", path: "." });
    if (said === "recite") return fauxAssistantMessage("a word or two ".repeat(2400));
    if (said.includes("slow")) return use("bash", { command: "sleep 3; echo slept" }, fauxText("One moment."));
    // Once: what pi sends again after compacting has room.
    if (said.includes("overflow") && !asked.some((one) => one.startsWith("The conversation history before")))
      return fauxAssistantMessage([], { stopReason: "error", errorMessage: "prompt is too long: 300000 tokens > 200000 maximum" });
    // Cut off partway through its reply, once; pi asks again.
    if (said === "flaky" && !flaked) {
      flaked = true;
      const partial = [fauxThinking("Forty?"), fauxText("It is most likely forty")];
      return fauxAssistantMessage(partial, { stopReason: "error", errorMessage: "529 overloaded_error: Overloaded" });
    }
    if (said === "flaky") return fauxAssistantMessage("It is most likely forty-two.");
    const own = tools.find((name) => name.startsWith("mcp__"));
    if (said.includes("app tool") && own) return use(own, { asked: said });
    // As without a network, until a file `online` is in its folder.
    if (said === "offline" && !existsSync("online"))
      return fauxAssistantMessage([], { stopReason: "error", errorMessage: "getaddrinfo ENOTFOUND api.example.com" });
    if (said.includes("fail")) return fauxAssistantMessage([], { stopReason: "error", errorMessage: "The fake model failed" });
    if (said.includes("think")) return fauxAssistantMessage([fauxThinking("Let me think."), fauxText("I thought.")]);
    if (said.includes("what did I say")) return fauxAssistantMessage(`You said: ${asked.slice(0, -1).join(", ")}`);
    return fauxAssistantMessage(`OK: ${said.slice(0, REPEATED)}`);
  };
  // Each request is answered from its own context, so no script runs out.
  const next = () =>
    faux.setResponses([
      (context, _options, _state, model) => {
        next();
        const log = process.env[FAKE_LOG];
        if (log) {
          const messages = transformMessages(context.messages, model);
          appendFileSync(log, `${JSON.stringify({ model: model.id, messages })}\n`);
        }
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
