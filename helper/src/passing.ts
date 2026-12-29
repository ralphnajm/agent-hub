// Tells the errors that pass by themselves from those that don't: the app waits
// them out, once pi's own tries are used up. An error is all pi keeps of a
// failed request, so this goes by what the runtime and the providers say.
import { isRetryableAssistantError } from "@earendil-works/pi-ai";
import type { Passing } from "./protocol.ts";

/** Codes of the runtime's network errors, which it says also when a proxy or a relay passes them on. */
const NO_NETWORK =
  /(?<![a-z0-9_])(?:getaddrinfo|ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ECONNRESET|ECONNABORTED|ETIMEDOUT|EPIPE|ENETDOWN|ENETUNREACH|ENETRESET|EHOSTDOWN|EHOSTUNREACH|ConnectionRefused|FailedToOpenSocket)(?![a-z0-9_])/i;
/** A limit's, which has its own handling: the plan's reset, not a moment, is what it takes. */
const LIMIT = /rate.?limit|too many requests|usage.?limit|(?<![a-z0-9])429(?![a-z0-9])/i;
const SERVER = /(?<![a-z0-9])5\d\d(?![a-z0-9])/;
/** The same in words, for what comes without a code. A stream that stalls isn't one: the provider was there. */
const UNREACHED =
  /connection lost before a response|connection (?:was )?(?:refused|reset|timed out)|unable to connect|failed to connect|fetch failed|network.?error|socket hang up|reset before headers|(?:connect|connection) timeout|headers timed out|operation timed out/i;

export function passing(error: string): Passing | undefined {
  if (LIMIT.test(error)) return undefined;
  if (NO_NETWORK.test(error)) return "unreachable";
  if (!SERVER.test(error) && UNREACHED.test(error)) return "unreachable";
  return isRetryableAssistantError({ stopReason: "error", errorMessage: error } as never) ? "busy" : undefined;
}
