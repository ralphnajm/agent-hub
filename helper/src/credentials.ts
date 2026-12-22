import type { Credential, CredentialInfo, CredentialStore } from "@earendil-works/pi-ai";
import type { Token } from "./protocol.ts";

/** Asked for a new one this long before a token expires, as pi does. */
const MARGIN_MS = 5 * 60_000;

/**
 * The turn's access tokens. Refreshing one takes the refresh token, which
 * works once and stays with the app: pi's own refresh never runs, the app is
 * asked instead.
 */
export class AppCredentials implements CredentialStore {
  private readonly tokens = new Map<string, Token>();
  private readonly waiting = new Map<string, PromiseWithResolvers<Token>>();

  constructor(private readonly ask: (provider: string, refused?: number) => void) {}

  /** The app has none to give: what waits for one fails. */
  fail(provider: string, error: string) {
    this.waiting.get(provider)?.reject(new Error(error));
    this.waiting.delete(provider);
  }

  /** A token of the app's: the first, or the answer to a question for one. */
  give(token: Token) {
    this.tokens.set(token.provider, token);
    this.waiting.get(token.provider)?.resolve(token);
    this.waiting.delete(token.provider);
  }

  async read(provider: string): Promise<Credential | undefined> {
    return credential(this.tokens.get(provider));
  }

  async list(): Promise<readonly CredentialInfo[]> {
    return [...this.tokens.keys()].map((providerId) => ({ providerId, type: "oauth" }));
  }

  /** pi writes only to refresh. */
  async modify(provider: string): Promise<Credential | undefined> {
    const token = this.tokens.get(provider);
    if (!token || token.expires - MARGIN_MS > Date.now()) return credential(token);
    return credential(await this.another(provider));
  }

  /** A token in place of `refused`, which the provider didn't take. */
  async renewed(provider: string, refused: string): Promise<string | undefined> {
    const token = this.tokens.get(provider);
    if (!token) return undefined;
    // Another request's answer may have replaced it already.
    if (token.access !== refused) return token.access;
    return (await this.another(provider, token.expires)).access;
  }

  private another(provider: string, refused?: number): Promise<Token> {
    let waiting = this.waiting.get(provider);
    if (!waiting) {
      waiting = Promise.withResolvers<Token>();
      this.waiting.set(provider, waiting);
      this.ask(provider, refused);
    }
    return waiting.promise;
  }

  async delete(): Promise<void> {}
}

function credential(token: Token | undefined): Credential | undefined {
  if (!token) return undefined;
  const { access, expires } = token;
  return { type: "oauth", access, refresh: "", expires };
}
