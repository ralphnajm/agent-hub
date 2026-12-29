import { expect, test } from "bun:test";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { passing } from "../src/passing.ts";
import { ask, folder } from "./helper.ts";

const kinds: [ReturnType<typeof passing>, string[]][] = [
  [
    "unreachable",
    [
      "Claude Code upstream connection lost before a response (status unknown, capture incomplete, relay failure Error: getaddrinfo ENOTFOUND api.anthropic.com)",
      "Claude Code upstream stream ended before message_stop (status 200, capture incomplete, relay failure Error: read ECONNRESET)",
      "ECONNREFUSED: Unable to connect. Is the computer able to access the url?",
      "connect EHOSTUNREACH 160.79.104.10:443",
      "Codex SSE response headers timed out after 500ms",
      "WebSocket connection to 'wss://chatgpt.com/' failed: Failed to connect",
      "Couldn't refresh the ChatGPT sign-in: OpenAI Codex token refresh error: getaddrinfo ENOTFOUND auth.openai.com",
    ],
  ],
  [
    "busy",
    [
      "Claude Code upstream server error (status 529, capture incomplete)",
      "529 overloaded_error: Overloaded",
      "504 Gateway Timeout: upstream connection timeout",
      "Claude Code stream timed out",
    ],
  ],
  [
    undefined,
    [
      "The ChatGPT sign-in ran out",
      "Couldn't refresh the ChatGPT sign-in: OpenAI Codex token refresh failed (401)",
      "Not logged in · Please run /login",
      "Claude Code plan limit (quota exceeded).",
      "You have hit your ChatGPT usage limit (plus plan).",
      "Incomplete Claude Code upstream response (status 429, capture incomplete, upstream said: rate_limit_error)",
      "The fake model failed",
      "Stopped",
    ],
  ],
];

for (const [kind, errors] of kinds) {
  test(`an error that is ${kind ?? "no passing one"}`, () => {
    for (const error of errors) expect([error, passing(error)]).toEqual([error, kind]);
  });
}

test("a network gone for longer than pi's own tries is told, and the turn goes through once it's back", async () => {
  using dir = folder();
  const turn = await ask(dir.path, "offline");
  const settled = await turn.until("settled");
  expect(settled).toEqual({ type: "settled", error: "getaddrinfo ENOTFOUND api.example.com", passing: "unreachable" });
  expect(turn.all("dropped").length).toBeGreaterThan(1);
  // Taken back to before the message, as the app does, the agent has it once.
  const entries = turn.all("entry").map((said) => said.entry);
  const at = entries.findIndex((entry) => entry.type === "message" && entry.message.role === "user");
  writeFileSync(join(dir.path, "online"), "");
  const { sessionId } = await turn.until("ready");
  const again = await ask(dir.path, "what did I say", { entries: entries.slice(0, at), sessionId });
  expect(again.text()).toBe("You said: ");
}, 40_000);
