// What the app asks of the ChatGPT sign-in outside a turn, one process each:
// signing in, refreshing the token, reading the plan's usage and naming a chat.
// Secrets come on stdin and go out on stdout, never in the arguments, the
// environment or an error.
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import type { AuthEvent, AuthPrompt, OAuthCredential } from "@earendil-works/pi-ai";
import { registerBunOAuthFlows } from "@earendil-works/pi-ai/bun-oauth";
import { openaiCodexProvider } from "@earendil-works/pi-ai/providers/openai-codex";
import { accountId, BACKEND, fromUsage, redirectFetch, standInCallback } from "./chatgpt.ts";
import { AppCredentials } from "./credentials.ts";
import { prepare } from "./environment.ts";
import type { SignedIn, SignInStep, Token } from "./protocol.ts";

const say = (value: unknown) => process.stdout.write(`${JSON.stringify(value)}\n`);

function start() {
  prepare(process.env, tmpdir());
  standInCallback(process.env);
  registerBunOAuthFlows();
  redirectFetch();
}

function oauth() {
  const flow = openaiCodexProvider().auth.oauth;
  if (!flow) throw new Error("pi changed: openai-codex has no sign-in");
  return flow;
}

const signedIn = ({ access, refresh, expires }: OAuthCredential): SignedIn => ({ access, refresh, expires });

/** An error without what a response held: some of pi's quote it whole, tokens and all. */
export function safe(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  return message.split("{")[0]!.replace(/eyJ[\w-]+\.[\w-]+\.[\w-]+/g, "…").trim().replace(/[:(]$/, "");
}

/** The JSON object the app writes on stdin. */
async function input<T>(): Promise<T> {
  return JSON.parse(await new Response(Bun.stdin.stream()).text()) as T;
}

/** Signs in through the browser, or with a code entered on another device. */
export async function signIn(method: string | undefined) {
  start();
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
  const interaction = {
    // Stopped by ending this process, as Ctrl+C in the terminal does.
    signal: new AbortController().signal,
    prompt: (prompt: AuthPrompt) => {
      if (prompt.type === "select") return Promise.resolve(method === "device" ? "device_code" : "browser");
      // The redirect address, pasted when the browser couldn't reach this machine.
      return new Promise<string>((resolve, reject) => {
        lines.once("line", resolve);
        prompt.signal?.addEventListener("abort", () => reject(new Error("Aborted")), { once: true });
      });
    },
    notify: (event: AuthEvent) => {
      if (event.type === "auth_url") say({ type: "url", url: event.url } satisfies SignInStep);
      else if (event.type === "device_code") {
        say({ type: "code", url: event.verificationUri, code: event.userCode } satisfies SignInStep);
      }
    },
  };
  try {
    say({ type: "done", ...signedIn(await oauth().login(interaction)) } satisfies SignInStep);
  } catch (error) {
    say({ type: "failed", error: safe(error) } satisfies SignInStep);
  }
  lines.close();
}

/** Spends the refresh token for a new one and a new access token. */
export async function refresh() {
  start();
  const { refresh } = await input<{ refresh: string }>();
  try {
    say(signedIn(await oauth().refresh({ type: "oauth", access: "", refresh, expires: 0 }, AbortSignal.timeout(30_000))));
  } catch (error) {
    const message = safe(error);
    // The server's no to this token: only signing in again helps.
    say({ error: message, signIn: /refresh failed \((400|401|403)\)/.test(message) });
  }
}

/** The plan's usage, as `wham/usage` has it now, with no model call. */
export async function usage() {
  start();
  const { access } = await input<{ access: string }>();
  const response = await fetch(`${BACKEND}/wham/usage`, {
    headers: { Authorization: `Bearer ${access}`, "chatgpt-account-id": accountId(access) ?? "", originator: "pi" },
    signal: AbortSignal.timeout(20_000),
  });
  if (response.status === 401) return say({ refused: true });
  // The body of a failure isn't repeated: it may name the account.
  if (!response.ok) throw new Error(`ChatGPT's usage answered ${response.status}`);
  say(fromUsage(await response.json()));
}

/** A title for a chat, from a small model. */
export async function title() {
  start();
  const { prompt, token } = await input<{ prompt: string; token: Token }>();
  const { offered, runtime } = await import("./turn.ts");
  const credentials = new AppCredentials(() => {});
  credentials.give(token);
  const models = await runtime(credentials);
  // The smallest of the newest.
  const listed = offered(models, true).filter((model) => model.id.startsWith("openai-codex/"));
  const small = (listed.find((model) => model.id.endsWith("-luna")) ?? listed[0])!.id.slice("openai-codex/".length);
  const reply = await models.completeSimple(
    models.getModel("openai-codex", small)!,
    { messages: [{ role: "user", content: prompt, timestamp: Date.now() }] },
    { reasoning: "low", signal: AbortSignal.timeout(40_000) },
  );
  if (reply.stopReason === "error") throw new Error(safe(reply.errorMessage ?? "The model failed"));
  process.stdout.write(reply.content.map((block) => (block.type === "text" ? block.text : "")).join(""));
}
