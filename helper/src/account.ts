// What the app asks of the ChatGPT sign-in outside a turn, one process each:
// signing in, refreshing the token, reading the plan's usage, redeeming a banked
// reset of its limits and naming a chat.
// Secrets come on stdin and go out on stdout, never in the arguments, the
// environment or an error.
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import type { AuthEvent, AuthPrompt, OAuthCredential } from "@earendil-works/pi-ai";
import { registerBunOAuthFlows } from "@earendil-works/pi-ai/bun-oauth";
import { openaiCodexProvider } from "@earendil-works/pi-ai/providers/openai-codex";
import {
  accountDigest,
  accountId,
  BACKEND,
  fromRedeemed,
  fromResets,
  fromUsage,
  redirectFetch,
  resetCount,
  standInCallback,
} from "./chatgpt.ts";
import { AppCredentials } from "./credentials.ts";
import { prepare } from "./environment.ts";
import type { Redeem, Redeemed, SignedIn, SignInStep, Token } from "./protocol.ts";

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

/** A request to the backend about the plan, as the Codex CLI makes them. */
const ask = (access: string, path: string, within: number, body?: unknown) =>
  fetch(`${BACKEND}/wham/${path}`, {
    method: body ? "POST" : "GET",
    headers: {
      Authorization: `Bearer ${access}`,
      "chatgpt-account-id": accountId(access) ?? "",
      originator: "pi",
      ...(body ? { "content-type": "application/json" } : {}),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
    signal: AbortSignal.timeout(within),
  });

/** The banked resets there are, each with its expiry; nothing when they can't be read, which the usage doesn't wait for. */
async function listedResets(access: string): Promise<unknown> {
  try {
    const response = await ask(access, "rate-limit-reset-credits", 7_000);
    return response.ok ? await response.json() : undefined;
  } catch {
    return undefined;
  }
}

/** The plan's usage, as `wham/usage` has it now, with no model call. */
export async function usage() {
  start();
  const { access } = await input<{ access: string }>();
  const response = await ask(access, "usage", 20_000);
  if (response.status === 401) return say({ refused: true });
  // The body of a failure isn't repeated: it may name the account.
  if (!response.ok) throw new Error(`ChatGPT's usage answered ${response.status}`);
  const body: unknown = await response.json();
  const listed = resetCount(body) ? await listedResets(access) : undefined;
  const resets = fromResets(body, listed, accountDigest(access));
  say({ ...fromUsage(body), ...(resets ? { resets } : {}) });
}

/** Redeems one banked reset of the plan's limits, which can't be undone: only ever what the user confirmed. */
export async function reset() {
  start();
  const { access, account, credit, key } = await input<Redeem>();
  const answer = (redeemed: Redeemed) => say(redeemed);
  // Another account signed in since: its resets aren't the ones the user saw.
  if (account && account !== accountDigest(access)) return answer({ outcome: "other_account" });
  const body = { redeem_request_id: key, ...(credit ? { credit_id: credit } : {}) };
  const response = await ask(access, "rate-limit-reset-credits/consume", 20_000, body);
  if (response.status === 401) return answer({ refused: true });
  if (!response.ok) throw new Error(`ChatGPT's reset answered ${response.status}`);
  const redeemed = fromRedeemed(await response.json());
  if (!redeemed) throw new Error("ChatGPT's reset answered in a way Hub doesn't know");
  answer(redeemed);
}

/** A title for a chat, from a small model: of the ChatGPT plan with a `token`, else Claude's Haiku through `claude`. */
export async function title() {
  start();
  const { prompt, token, claude } = await input<{ prompt: string; token?: Token; claude?: string }>();
  if (!token) {
    if (claude) process.stdout.write(await (await import("./claude.ts")).title(claude, prompt));
    return;
  }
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
