// A bot's own thread: the part of the prompt that says who it is, and the
// handoff it writes when pi is about to compact its conversation.
import { getCurrentSystemMessage } from "@earendil-works/pi-ai";
import type { AgentSession, ExtensionFactory, SessionBeforeCompactEvent, SessionEntry } from "@earendil-works/pi-coding-agent";
import type { FromHelper } from "./protocol.ts";

/** The prompt section a bot is told of itself in. */
const BOT = "bot";

/** What the app answers a handoff with. */
export interface Done {
  /** What the bot is told of itself from now on. */
  prompt: string;
  /** What stands for the compacted part of the conversation; none leaves it to pi's own summary. */
  summary?: string;
}

/**
 * A bot's own part of the prompt: the one its conversation already has, else
 * `prompt`. Kept as it is from turn to turn, so what the bot writes to its
 * memory doesn't change what the provider has cached, until a compaction
 * takes the cache anyway ([`Handoff`]).
 */
export const botSection =
  (prompt: string): ExtensionFactory =>
  (pi) => {
    pi.on("before_agent_start", (event, ctx) => {
      const messages = ctx.sessionManager.buildSessionProjection().messages;
      const stored = getCurrentSystemMessage(messages)?.sections?.[BOT];
      // pi stores a section inside its tags.
      const kept = stored?.slice(`<${BOT}>\n`.length, -`\n</${BOT}>`.length);
      event.systemPromptOptions.sections = { ...event.systemPromptOptions.sections, [BOT]: kept ?? prompt };
    });
  };

/** Puts `prompt` in the conversation as what the bot is told of itself from here on. */
function tell(session: AgentSession, prompt: string) {
  const sections = { [BOT]: `<${BOT}>\n${prompt}\n</${BOT}>` };
  session.sessionManager.appendMessage({ role: "system", content: "", sections, timestamp: Date.now() });
  // A running turn builds its prompt from a copy of its own, which would put the old one back before the next
  // request. pi has no way to change it from outside.
  if (!("_runSystemPromptOptions" in session)) throw new Error("pi changed: AgentSession._runSystemPromptOptions is gone");
  const run = session as unknown as { _runSystemPromptOptions?: { sections?: Record<string, string> } };
  const options = run._runSystemPromptOptions;
  if (options) options.sections = { ...options.sections, [BOT]: prompt };
}

/**
 * Has the bot write what stands for the part of its conversation that pi is
 * about to compact, in a session of its own beside the turn: none of it joins
 * the conversation. Every compaction also gives the bot today's part of the
 * prompt, from the app.
 */
export class Handoff {
  /** The turn's own session. */
  session?: AgentSession;
  /** Whether the app was asked in this turn. */
  asked = false;
  /** A plan refused work since the handoff began. */
  limited = false;
  /** Stopped or refused once, it isn't tried again in this turn. */
  private putOff = false;
  private answer?: PromiseWithResolvers<Done>;

  /**
   * `write` runs the bot on the conversation `entries` and gives back its
   * reply, or nothing when it couldn't write one.
   */
  constructor(
    private readonly send: (message: FromHelper) => void,
    private readonly write: (entries: SessionEntry[], signal: AbortSignal) => Promise<string | undefined>,
  ) {}

  readonly extension: ExtensionFactory = (pi) => {
    pi.on("session_before_compact", (event) => this.before(event));
  };

  done(done: Done) {
    this.answer?.resolve(done);
  }

  /** The app has gone. */
  ended() {
    this.answer?.reject(new Error("Stopped"));
  }

  /**
   * Tells the app the bot's session starts over in place, with what it wrote
   * for that if it did, and gives the bot the part of the prompt it answers
   * with. Returns the summary it answers with.
   */
  async refresh(text?: string): Promise<string | undefined> {
    this.asked = true;
    this.answer = Promise.withResolvers<Done>();
    this.send({ type: "handoff", text });
    const { prompt, summary } = await this.answer.promise;
    tell(this.session!, prompt);
    return summary;
  }

  private async before({ preparation, branchEntries, reason, signal }: SessionBeforeCompactEvent) {
    // A conversation that overflowed has no room to write in, and is compacted whatever happens.
    const overflow = reason === "overflow";
    if (this.putOff && !overflow) return { cancel: true };
    this.limited = false;
    const text = overflow ? undefined : await this.write(branchEntries, signal);
    if (!overflow && (signal.aborted || this.limited)) {
      this.putOff = true;
      return { cancel: true };
    }
    const summary = await this.refresh(text);
    if (summary === undefined) return;
    const { firstKeptEntryId, tokensBefore } = preparation;
    return { compaction: { summary, firstKeptEntryId, tokensBefore } };
  }
}
