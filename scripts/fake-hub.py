#!/usr/bin/env python3
"""A stand-in for Agent Hub's own agent (`agent-hub-pi`), which the UI checks run on (scripts/check-ui.sh) and some
of the runner's tests: one turn a process, as `helper/src/protocol.ts` has it. It never reaches a model.

    fake-hub.py --version   the version of pi it says it is
    fake-hub.py --models    MODELS, of the plans named after it; in a check, once no file `hold-models` is in its
                            state folder
    fake-hub.py --usage     the ChatGPT plan's usage: its 5-hour window is used up after `limit`, until it resets
    fake-hub.py --title     names a chat as fake-claude.py does: `autoname` and `failtitle` in the message
    fake-hub.py             a turn

A turn runs on the model it's asked for, else the first there is: signed in to ChatGPT, the first of MODELS; else
`fake/echo`, which is on no plan.

A word in the message picks the turn. Those that go only by the start of the message:

    call <name> <JSON arguments>   calls that tool of the app's, and replies with what it answers
    on go …            says nothing until a file `go` is in its folder, then does what the rest says
    lost               ends before the message is in the conversation
    charged            Claude answers, but charges usage credits, until an hour from now
    refused            Claude's plan refuses it until an hour from now
    expired            asks for a new token, and replies with what it got
    fills              in a bot's thread: hands over as the helper does before compacting, waiting for the app's
                       answer, which it adds to `hub-handoffs.jsonl`, and replies `OK: <message>`
    race               settles as soon as a message is sent into it, without answering that
    take               takes that message in, and replies to both
    drops              thinks and writes half a reply, and once the folder has a file `go` drops it as when its
                       request failed, and replies "Whole."
    die                ends without settling
    fail               settles with an error
    unplugged          a bash call, and then the network is gone: makes the file `offline` (below)
    unavailable        the provider answers with an error of its own, each time

The others mean what they do in scripts/fake-claude.py, in the helper's own messages (it asks for no permission):

    tool, permission   a bash call, then "DONE"
    question           ask_user with one question, then "<the answer>."; the request's id is `question-<n>` in the
                       conversation's nth turn
    questions          ask_user with two (QUESTIONS of fake-claude.py), then "Answers: <question>=<answer>; …"
    thinking           thinks, then replies
    edit               an edit of `notes.txt`, then "DONE"
    error              settles with an error
    limit              the model's plan refuses it, for an hour, or with `briefly` for 2 s
    whichsetup         "Model: <its model>; effort: <its effort>."
    paced              words, two calls of one command and a long reply, each held until a file `pace-<n>` (1 to 4) is
                       in the check's state folder, for telling what moves as each comes
    narrate, busy, slow, hush, mute, serveit, whoami, whereami, status-for-bot, make a trial bot
    background job     a command run in the background, which the app tells it of when it ends: it goes on then; with
                       `until <file>` and `then check` as there
    Squash-merge …     an approved pull request's merge
    Plan for …         a ticket's planner: the version counts the planner messages of the conversation it was given
    wordless           a bash call, and no word; asked once more for its answer in the inbox, it gives one, or
                       with `always` still none
    thanks             in a reply in the inbox: "NO_REPLY"
    anything else      "OK: <message>"

A reply in the user's inbox, or an automation's message, is played as what the user or the automation wrote: the rest
of what the app says with it (NOTED, REPLIED) picks nothing and isn't echoed.

and so does what it says to the app's own messages: a restart, a limit's reset, a worker's request, a handoff.

While a file `offline` is where the prompts are logged, every turn ends as without a network, its message in the
conversation.

A message sent into the turn is taken in once the running tool call ends, or else after the reply.

Its conversation is an entry each for a message and a reply, after a first one that's neither. Each prompt is added to
`hub-prompts.jsonl` in the folder it works in, with its process, the model and the messages of the entries it was
given, and how many images came with it. As the app's helper in a check (`AR_TEST_HUB_HELPER`), both files are in the check's `$XDG_STATE_HOME` instead,
since a repo's folder would show them as changes; so is `fake-hub-<bot>.json`, a bot's environment, for bot-shell.py.
"""

import importlib.util
import json
import os
from pathlib import Path
import re
import select
import sys
import time

# What the words mean is fake-claude.py's.
sys.dont_write_bytecode = True
_spec = importlib.util.spec_from_file_location("fake_claude", Path(__file__).resolve().with_name("fake-claude.py"))
claude = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(claude)

EFFORTS = ["low", "medium", "high", "xhigh", "max"]
CHATGPT, CLAUDE = "openai-codex", "claude-code"
# As the real helper lists them.
MODELS = [
    {"id": f"{provider}/{model}", "name": name, "efforts": EFFORTS}
    for provider, model, name in [
        (CHATGPT, "gpt-6.2-sol", "GPT-6.2 Sol"),
        (CHATGPT, "gpt-6.2-astra", "GPT-6.2 Astra"),
        (CHATGPT, "gpt-6-luna", "GPT-6 Luna"),
        (CLAUDE, "default", "Default (Claude Opus 5.5)"),
        (CLAUDE, "claude-opus-5-5", "Claude Opus 5.5"),
        (CLAUDE, "claude-fable-5-2", "Claude Fable 5.2"),
        (CLAUDE, "claude-sonnet-5-5", "Claude Sonnet 5.5"),
        (CLAUDE, "claude-haiku-5-5", "Claude Haiku 5.5"),
    ]
]
# And older ones, for a check of the pickers that put those aside.
if os.environ.get("FAKE_HUB_OLDER"):
    MODELS += [{"id": f"{provider}/{model}", "name": name, "efforts": EFFORTS} for provider, model, name in [
        (CHATGPT, "gpt-6.1-sol", "GPT-6.1 Sol"),
        (CLAUDE, "claude-opus-5", "Claude Opus 5"),
        (CLAUDE, "claude-sonnet-5", "Claude Sonnet 5"),
    ]]
FAKE = [{"id": f"fake/{name.lower()}", "name": name, "efforts": []} for name in ("Echo", "Small")]
# What stands before the new message when an earlier one never reached the agent (UNHEARD_END in src/runner.rs).
UNHEARD_END = "What's sent now:\n\n"
# What goes after a message whose turn is answered in the inbox (src/runner/elsewhere.rs), and what's ahead of the user's
# reply there (ar_tasks::bot_posts), also as the bot is asked for its answer once more.
NOTED = "\n\nYour last words in this turn go "
REPLIED = "The user's reply now:\n\n"
ONCE_MORE = "This is still without your answer"
# What the app says of a command left in the background (ar_tools::processes::ended).
ENDED = "Your background command"
QUESTION = {"question": "Which color do you prefer?", "header": "Color",
            "options": [{"label": "Red", "description": "Pick red"}, {"label": "Blue", "description": "Pick blue"}]}
QUESTIONS = [{**{key: value for key, value in question.items() if key != "multiSelect"},
              "multiple": question["multiSelect"]} for question in claude.QUESTIONS]


def of_plans(plans):
    return [model for model in MODELS if model["id"].split("/")[0] in plans]


def ok(text):
    """The plain reply to `text`, on one line as fake-claude.py's, so the lines of a message are found in it alone."""
    return "OK: " + " ".join(text.split())


def limit_file(name):
    """Where a used-up limit is noted for the usage reads, in a check's own folders."""
    state = os.environ.get("XDG_STATE_HOME")
    return Path(state) / name if state else None


def say(message):
    print(json.dumps(message), flush=True)


class Stopped(Exception):
    """The app stopped the turn."""


class Turn:
    def __init__(self):
        self.buffer = b""
        self.entries = []
        self.calls = 0
        # Messages sent into the turn, until taken in.
        self.steers = []

    # What the app says.

    def read(self, timeout=None):
        """The app's next message, or None after `timeout` seconds; its end is this one's."""
        deadline = None if timeout is None else time.time() + timeout
        while b"\n" not in self.buffer:
            left = None if deadline is None else max(0, deadline - time.time())
            if not select.select([sys.stdin], [], [], left)[0]:
                return None
            chunk = os.read(sys.stdin.fileno(), 65536)
            if not chunk:
                sys.exit(0)
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line)

    def hear(self, timeout=None):
        """The next message that isn't about the turn itself: those are done as they come."""
        deadline = None if timeout is None else time.time() + timeout
        while message := self.read(None if deadline is None else max(0, deadline - time.time())):
            kind = message["type"]
            if kind == "abort":
                raise Stopped
            if kind == "steer":
                self.steers.append(message)
            elif kind == "recall":
                kept = [steer for steer in self.steers if steer["id"] != message["id"]]
                if len(kept) < len(self.steers):
                    self.steers = kept
                    say({"type": "steered", "id": message["id"], "taken": False})
            else:
                return message
        return None

    def rest(self, seconds):
        """Works for `seconds`, or until stopped with None."""
        deadline = None if seconds is None else time.time() + seconds
        while deadline is None or time.time() < deadline:
            self.hear(None if deadline is None else max(0, deadline - time.time()))

    def take_in(self):
        """Takes in what was sent into the turn; returns the texts."""
        taken, self.steers = self.steers, []
        for steer in taken:
            say({"type": "steered", "id": steer["id"], "taken": True})
            self.add_message("user", steer["text"])
        return [steer["text"] for steer in taken]

    # What it says.

    def add(self, kind, **more):
        parent = self.entries[-1]["id"] if self.entries else None
        entry = {"type": kind, "id": os.urandom(4).hex(), "parentId": parent, **more}
        self.entries.append(entry)
        say({"type": "entry", "format": 3, "entry": entry})

    def add_message(self, role, text):
        self.add("message", message={"role": role, "content": text})

    def reply(self, *parts, pause=0.0):
        """Says `parts`, one every `pause` seconds."""
        say({"type": "text_start"})
        said = ""
        try:
            for part in parts:
                said += part
                say({"type": "text", "delta": part})
                if pause:
                    self.rest(pause)
        finally:
            self.add_message("assistant", said)

    def tool(self, name, args, run, tool_id=None):
        """A call of the tool `name`: `run`, given its id, does it and returns its output and whether it failed."""
        self.calls += 1
        tool_id = tool_id or f"call-{self.calls}-{os.urandom(4).hex()}"
        say({"type": "tool_start", "id": tool_id, "name": name, "args": args})
        try:
            output, failed = run(tool_id)
        except Stopped:
            say({"type": "tool_end", "id": tool_id, "output": "Stopped", "isError": True})
            raise
        say({"type": "tool_end", "id": tool_id, "output": output, "isError": failed})
        return output, failed

    def bash(self, command, seconds, output):
        """A bash call that seems to take `seconds`; returns what was sent into the turn meanwhile."""
        def run(_):
            self.rest(seconds)
            return output, False
        self.tool("bash", {"command": command}, run)
        return self.take_in()

    def ask_app(self, name, args, shown=None, call_id=None):
        """Has the app run its tool `name`, shown as a call of `shown` (a name and its arguments) if given."""
        def run(tool_id):
            say({"type": "tool_call", "id": tool_id, "name": name, "args": args})
            try:
                while (message := self.hear())["type"] != "tool_result":
                    pass
            except Stopped:
                say({"type": "tool_cancel", "id": tool_id})
                raise
            return message["content"][0]["text"], message["isError"]
        return self.tool(*(shown or (name, args)), run, call_id)

    def call_tool(self, tool, args):
        """Calls Agent Hub's own `tool`; its answer."""
        return self.ask_app("mcp__agent-hub__" + tool, args)[0]

    def work(self, *steps, multiline=False):
        """A bash call of each of `steps` that is a number of seconds, and the agent's words for each that is a text;
        returns what was sent into the turn meanwhile."""
        taken = []
        for number, step in enumerate(steps, 1):
            if isinstance(step, str):
                self.reply(step)
            else:
                command = f"sleep {step}" + ("\nprintf 'Step complete'" if multiline else "")
                taken += self.bash(command, step, f"step {number} done")
        return taken

    def ask(self, questions):
        """Asks the user; the answers in the order of `questions`, or None when they skipped them."""
        turn = sum(entry["type"] == "message" and entry["message"]["role"] == "user" for entry in self.entries)
        said, failed = self.ask_app("ask_user", {"questions": questions}, call_id=f"question-{turn}")
        if failed:
            return None
        lines = said.splitlines()[1:]
        return [line.removeprefix(f"- {asked['question']} ") for asked, line in zip(questions, lines)]

    # Turns.

    def refused_by(self, plan, seconds):
        """`plan` refuses work for `seconds`; the error the turn ends with."""
        until = int(time.time()) + seconds
        on_claude = plan == CLAUDE
        window = ({"id": "five_hour", "label": "5-hour"} if on_claude else {"id": "primary", "minutes": 300})
        limits = {"windows": [{**window, "usedPercent": 100, "resetsAt": until}], "limited": True, "until": until}
        if file := limit_file("fake-claude-limit" if on_claude else "fake-hub-limit"):
            file.write_text(str(until))
        if on_claude:
            say({"type": "limits", "provider": CLAUDE, "limits": limits})
            return "Claude Code plan limit (quota exceeded)."
        say({"type": "limits", "limits": {"plan": "plus", **limits}})
        return "You have hit your ChatGPT usage limit (plus plan)."

    def run(self):
        self.opened = opened = self.read()
        self.cwd = opened["cwd"]
        self.entries.extend(opened["entries"])
        before = [entry["message"]["content"] for entry in self.entries if entry["type"] == "message"]
        plans = [name for name, given in ((CHATGPT, opened.get("token")), (CLAUDE, opened.get("claude"))) if given]
        models = of_plans(plans)
        if CHATGPT not in plans:
            models = FAKE + models
        self.model = opened.get("model") or models[0]["id"]
        self.effort = opened.get("effort") or (None if self.model.startswith("fake/") else "medium")
        say({"type": "ready", "sessionId": opened.get("sessionId") or f"hub-session-{os.urandom(4).hex()}",
             "model": self.model, "effort": self.effort, "models": models})
        # None comes when the app only asks for the models.
        prompt = self.read()
        text = prompt["text"]
        self.log(opened, prompt, before)
        if not self.entries:
            self.add("model_change")
        if text.startswith("lost"):
            sys.exit(3)
        self.add_message("user", text)
        try:
            error = self.offline() or self.answer(text)
            # What came too late for the turn's calls goes on in it, as pi does.
            while not error and self.steers:
                error = self.answer("\n".join(self.take_in()))
        except Stopped:
            error = "Stopped"
        if not error:
            say({"type": "usage", "tokens": 10, "costUsd": 0, "context": {"used": 10, "max": 100}})
        passing = {self.UNREACHED: "unreachable", self.UNAVAILABLE: "busy"}.get(error)
        say({"type": "settled", **({"error": error} if error else {}), **({"passing": passing} if passing else {})})
        # The app has let go of this process by now: nothing it says from here on is heard.
        say({"type": "text", "delta": "late"})

    # What the helper passes on without a network, and of a provider that has trouble.
    UNREACHED = ("Claude Code upstream connection lost before a response (status unknown, capture incomplete, relay "
                 "failure Error: getaddrinfo ENOTFOUND api.anthropic.com)")
    UNAVAILABLE = "Claude Code upstream server error (status 529, capture incomplete)"

    def offline(self):
        return self.UNREACHED if (self.log_folder() / "offline").exists() else None

    def unplugged(self, _):
        self.bash("make", 0.1, "Built")
        (self.log_folder() / "offline").touch()
        return self.offline()

    def unavailable(self, _):
        return self.UNAVAILABLE

    def log_folder(self):
        return Path(os.environ["XDG_STATE_HOME"] if "AR_TEST_HUB_HELPER" in os.environ else self.cwd)

    def log(self, opened, prompt, before):
        bot = opened.get("bot") or {}
        if "AR_TEST_HUB_HELPER" in os.environ and (name := os.environ.get("AGENT_HUB_BOT")):
            (self.log_folder() / f"fake-hub-{name}.json").write_text(json.dumps(dict(os.environ)))
        with open(self.log_folder() / "hub-prompts.jsonl", "a", encoding="utf-8") as log:
            log.write(json.dumps({
                "text": prompt["text"], "images": len(prompt.get("images") or []), "pid": os.getpid(), "session": opened.get("sessionId"), "model": opened.get("model"),
                "effort": opened.get("effort"), "before": before, "cwd": os.getcwd(),
                "system": opened["systemPrompt"], "bot": bot.get("prompt"),
                "handoff": bot.get("handoff", {}).get("due"), "readOnly": opened.get("readOnly"),
                "tools": [tool["name"] for tool in opened["tools"]]}) + "\n")

    def wait_for_go(self):
        while not os.path.exists(os.path.join(self.cwd, "go")):
            time.sleep(0.02)

    def answer(self, text):
        """Plays the turn `text` picks; the error it ends with, if it does."""
        if text.startswith(claude.CONTINUATION):
            # A handoff quotes the conversation: a word in that picks nothing.
            return self.reply("OK: " + text)
        text = text.split(NOTED)[0]
        if REPLIED in text:
            once_more = text.startswith(ONCE_MORE)
            text = text.split(REPLIED)[-1]
            if once_more:
                return None if "always" in text else self.reply("Here it is after all.")
            if text.lower().startswith("thanks"):
                return self.reply("NO_REPLY")
        elif automation := re.match(r"Automation a\d+ \(.*?\): (?=call |on go |wordless)", text):
            text = text[automation.end():]
        if text.startswith("Your questions were answered"):
            return self.reply(ok(text))
        if text.startswith("on go "):
            text = text.removeprefix("on go ")
            self.wait_for_go()
        turns = {"charged": self.charged, "refused": self.refused, "expired": self.expired, "fills": self.fills,
                 "call ": self.call, "race": self.race, "take": self.take, "drops": self.drops,
                 "die": self.die, "fail ": self.fail, "unplugged": self.unplugged, "unavailable": self.unavailable}
        for word, turn in turns.items():
            if (text + " ").startswith(word):
                return turn(text)
        # What the last process never took in comes along.
        text = text.split(UNHEARD_END)[-1]
        text, asked, reset = claude.what_is_asked(text)
        lowered = asked.lower()
        if quiet := claude.quiet_review(asked):
            return self.answer_quietly(*quiet)
        if claude.to_planner(text):
            return self.plan(text)
        if "Reply from thread " in text and "**Checked:** the index is ready." in text:
            return self.reply("Noted.")
        if merge := claude.merge_asked(text):
            return self.reply(claude.Session.squash(self, *merge))
        if "status-for-bot" in lowered:
            return self.reply(claude.STATUS)
        # What a bot's worker asks it: noted, unless the bot is to bring it to the user.
        if claude.FORWARDED in text:
            return self.question() if "escalate" in lowered else self.reply("Noted.")
        if text.startswith("Agent Hub restarted while you were working.") and self.opened.get("sessionId"):
            return self.restarted(text)
        if ENDED in text:
            return self.job_ended(text)
        if text.startswith("Your last turn was cut short") and claude.LIMIT_RESET in text:
            return self.reply("Back at it.")
        if reset and "count this notice" in text:
            return self.reply(f"Reset noted with: {text}")
        if "whereami" in lowered:
            return self.reply(f"I am in {self.cwd}.")
        if "whichsetup" in lowered:
            return self.reply(f"Model: {self.model}; effort: {self.effort}.")
        if "whoami" in lowered:
            named = re.search(r"You are (.+?), a bot in Agent Hub", (self.opened.get("bot") or {}).get("prompt", ""))
            return self.reply(f"I am {named.group(1)}." if named else "I am nobody's bot.")
        if lowered.strip() == "make a trial bot":
            return self.reply(claude.make_trial_bot(self.call_tool, "hub"))
        if "serveit" in lowered:
            return self.reply(self.call_tool("process_start", claude.WEB_SERVER))
        # A bot with nothing to say: it looks something up, then ends its turn without a reply.
        if "hush" in lowered:
            self.work("Let me check.", 1)
            return self.reply("NO_REPLY")
        if "wordless" in lowered:
            return self.wordless()
        if "paced" in lowered:
            return self.paced()
        if "mute" in lowered:  # Without a word on the way.
            self.work(0.1)
            return self.reply("NO_REPLY")
        if "narrate" in lowered:
            last = 30 if "hold" in lowered else 1
            return self.done("The build passes.", self.work(1, 1, claude.NARRATED[0], 1, claude.NARRATED[1], 1, last))
        if "busy until stopped" in lowered:
            self.reply("Working.")
            return self.rest(None)
        if "busy" in lowered:
            return self.done("Done.", self.work(20, 4, multiline="multiline" in lowered))
        if "background job" in lowered:
            return self.background_job(text, "then check" in lowered)
        if "slow" in lowered:
            return self.reply("Working on it, slowly:", *(f" step {n}." for n in range(1, 40)), pause=0.4)
        if "questions" in lowered:
            return self.questions()
        turns = {"permission": self.probe, "tool": self.probe, "question": self.question, "thinking": self.thinking,
                 "error": self.error, "limit": self.limit, "edit": self.edit}
        for word, turn in turns.items():
            if word in lowered:
                return turn(lowered)
        return self.reply(ok(text))

    def wordless(self):
        self.work(0.1)

    def paced(self):
        def held(number):
            while not (self.log_folder() / f"pace-{number}").exists():
                self.rest(0.05)
        say({"type": "text_start"})
        words = "I am reading how the parser takes in a line before I change what it does with an empty one. " * 3
        say({"type": "text", "delta": words})
        held(1)
        self.add_message("assistant", words)
        for number in (2, 3):
            self.tool("bash", {"command": "cargo test --workspace parser"}, lambda _, number=number: (held(number), ("ok", False))[1])
        reply = "\n\n".join(f"Point {n} of what I found in the parser." for n in range(1, 31))
        say({"type": "text_start"})
        say({"type": "text", "delta": reply})
        held(4)
        self.add_message("assistant", reply)

    def answer_quietly(self, review, falls_back):
        self.reply("I am checking the work on AH-1.")
        if falls_back:
            self.work(0.01)
            return self.reply(f"I couldn't post an answer on Review {review}.")
        # Keep the turn open while the test looks at the chat and opens the row.
        gate = Path(os.environ["XDG_DATA_HOME"], "finish-quiet-review")
        until = time.monotonic() + 40
        while not gate.exists() and time.monotonic() < until:
            self.rest(0.1)
        result = self.call_tool("pull_request_comment", {"pull_request": review, "text": "The answer belongs here."})
        assert f"Commented on pull request {review}" in result, result
        # Even if the agent forgets NO_REPLY, the answer was posted.
        return self.reply(f"I posted the answer on pull request {review}.")

    def done(self, text, taken):
        """The reply after some work, which says what it took in meanwhile."""
        self.reply(" ".join([text, "Noted:", " / ".join(taken)]) if taken else text)

    def charged(self, _):
        until = int(time.time()) + 3600
        say({"type": "limits", "provider": CLAUDE, "limits": {"windows": [], "limited": False},
             "charged": {"until": until}})
        return "Claude Code billing: a request was charged to Claude usage credits."

    def refused(self, _):
        return self.refused_by(CLAUDE, 3600)

    def expired(self, _):
        say({"type": "token_needed", "provider": CHATGPT, "refused": 1})
        answer = self.hear()
        self.reply(f"{answer['type']}: {answer.get('error', '')}")

    def fills(self, text):
        if self.opened.get("bot"):
            # As before a compaction, mid-turn: nothing of the handoff itself is told, only that it was written.
            say({"type": "handoff", "text": "Carry on: watch the index."})
            answer = self.hear()
            with open(self.log_folder() / "hub-handoffs.jsonl", "a", encoding="utf-8") as log:
                log.write(json.dumps(answer) + "\n")
        self.reply("OK: " + text)

    def call(self, text):
        _, name, args = text.split(" ", 2)
        said, failed = self.ask_app(name, json.loads(args))
        self.reply(("Refused: " if failed else "Heard: ") + said)

    def until_sent_into(self):
        self.reply("Working on it")
        while not self.steers:
            self.hear(0.02)

    def race(self, _):
        self.until_sent_into()
        self.steers.clear()

    def take(self, _):
        self.until_sent_into()
        for taken in self.take_in():
            self.reply("Took: " + taken)

    def drops(self, _):
        say({"type": "thinking_start"})
        say({"type": "thinking", "delta": "Hm."})
        # The half-written message is in its conversation too, marked as left out.
        self.reply("Half a rep")
        self.wait_for_go()
        say({"type": "dropped"})
        self.reply("Whole.")

    def die(self, _):
        sys.exit(3)

    def fail(self, _):
        return "The fake model failed"

    def probe(self, _):
        self.bash("echo hi > /tmp/ar-fixture-probe.txt", 0.1, "(no output)")
        self.reply("DONE")

    def question(self, _=None):
        answers = self.ask([QUESTION])
        self.reply(f"{answers[0]}." if answers else "Understood, I'll go on without an answer.")

    def questions(self):
        answers = self.ask(QUESTIONS)
        if answers is None:
            return self.reply("Understood, I'll go on without an answer.")
        given = (f"{asked['question']}={answer}" for asked, answer in zip(QUESTIONS, answers))
        return self.reply("Answers: " + "; ".join(given))

    def thinking(self, _):
        say({"type": "thinking_start"})
        say({"type": "thinking", "delta": "Let me think."})
        self.reply("I thought.")

    def error(self, _):
        return "There's an issue with the selected model. It may not exist or you may not have access to it."

    def limit(self, lowered):
        return self.refused_by(self.model.split("/")[0], 2 if "briefly" in lowered else 3600)

    def edit(self, _):
        edits = [{"oldText": "world", "newText": "there"}]
        self.tool("edit", {"path": "notes.txt", "edits": edits}, lambda _: ("Edited notes.txt", False))
        self.reply("DONE")

    def background_job(self, text, check):
        """Leaves a command running, which the app tells of when it ends, with the command: that picks the rest."""
        gate = re.search(r"background job until (\S+?)\.?(?:\s|$)", text)
        wait = f"until test -e '{gate.group(1)}'; do sleep 0.1; done" if gate else "sleep 2"
        command = f"{wait}; echo passed # the job" + (", then check" if check else "")
        shown = ("bash", {"command": command, "background": True})
        self.ask_app("bash_background", {"command": command, "shell": ["/bin/sh", "-c"]}, shown)
        self.reply("Started the job.")

    def job_ended(self, text):
        if "# the job" not in text:
            return self.reply(ok(text))
        if "# the job, then check" in text:
            return self.done("The job passed.", self.work(1, "Checking its output.", 1))
        return self.reply("The job passed, going on:", *(f" step {n}." for n in range(1, 31)), pause=0.3)

    def restarted(self, text):
        if claude.HELD_NOTE in text:
            return self.reply(claude.Session.held_answers(self, text))
        if "Reissue these unanswered requests" in text and "ask_user:" in text:
            return self.questions() if QUESTIONS[1]["question"] in text else self.question()
        return self.reply(f"Resumed session {self.opened['sessionId']}")

    def plan(self, text):
        ticket = re.search(r"\bAH-\d+\b", text)
        ticket = ticket.group() if ticket else "AH-?"
        if "nowrite" in text.lower():
            return self.reply(f"Read the code for {ticket}.")
        asked = [entry["message"] for entry in self.entries if entry["type"] == "message"]
        version = sum(message["role"] == "user" and claude.to_planner(message["content"]) for message in asked)
        answer = self.call_tool("task_plan", {"id": ticket, "plan": claude.plan_text(version, ticket)})
        return self.reply(f"Wrote plan v{version} of {ticket}. {answer}")

    # What fake-claude.py's `squash` goes on with.
    until_merged = claude.Session.until_merged


def usage():
    """The plan's usage as `--usage` prints it."""
    now = int(time.time())
    file = limit_file("fake-hub-limit")
    until = int(file.read_text()) if file and file.exists() else 0
    limited = until > now
    print(json.dumps({"plan": "plus", "complete": True, "limited": limited, **({"until": until} if limited else {}),
                      "windows": [{"id": "primary", "usedPercent": 100 if limited else 7, "minutes": 300,
                                   "resetsAt": until if limited else now + 18000},
                                  {"id": "secondary", "usedPercent": 12, "minutes": 10080, "resetsAt": now + 400000}]}))


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else None
    if mode == "--version":
        print("1.11.0 (pi)")
    elif mode == "--models":
        # Not for good: a check that fails leaves the file.
        held_until = time.monotonic() + 60
        while (state := os.environ.get("XDG_STATE_HOME")) and Path(state, "hold-models").exists():
            if time.monotonic() > held_until:
                break
            time.sleep(0.05)
        print(json.dumps(of_plans(sys.argv[2:])))
    elif mode == "--usage":
        usage()
    elif mode == "--title":
        print(claude.title(json.load(sys.stdin)["prompt"]))
    elif mode:
        sys.exit(f"fake-hub.py doesn't know {mode}")
    else:
        Turn().run()


if __name__ == "__main__":
    main()
