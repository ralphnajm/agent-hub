#!/usr/bin/env python3
"""A stand-in `claude` CLI for the headless UI checks (scripts/check-ui.sh),
answering the app the way Claude Code does, from the sessions recorded
under crates/ar-claude/tests/fixtures/<version>/. It never reaches a model.

    fake-claude.py --version        the recorded version
    fake-claude.py auth status      signed in; to the plan `FAKE_CLAUDE_PLAN` names, if it's set
    fake-claude.py auth login       signs in the account in the folder `FAKE_CLAUDE_ACCOUNT`, as if the browser came
    fake-claude.py auth logout      back after a moment, or with `browser-stays` in it once the code `good-code` is
                                    typed; signs it out. With the folder set, `auth status` says what these left
    fake-claude.py --input-format stream-json ...   a stream-json session, as Anthropic's Agent SDK starts one
                                    (behind the app's agent-hub-acp) and as the app asks it itself what it offers
    fake-claude.py -p ... -- PROMPT   with no stream-json: the one-shot request that
                                      names a chat, which answers the message's first
                                      line, or with `autoname` in it "Chat about <its
                                      first three words>"; with `failtitle` it fails. It has to
                                      be asked as the app does: Haiku, no tools, no MCP
                                      servers, nothing saved.

As Agent Hub's own agent runs it (pi-claude-code: `--permission-mode dontAsk` with
`--strict-mcp-config`), it lists the recorded models, or answers one request of
a turn, by a word in the last message:

    hit the limit    the plan refuses it, until an hour from now
    credits          answered, but charged to usage credits
    third party      refused as a third-party app
    slow             never answers
    run `<command>`  asks for that bash call, and replies with what it gave; with `heavy` too, the
                     call comes with a context of 100,000 tokens
    search <query>   asks for that search_web call, and replies with what it gave
    anything else    "Claude: <message> (after <n> messages)"

As its search runs it (`--tools WebSearch`), it gives the recorded search
(helper/tests/fixtures/search-claude.jsonl), changed by a word in the query:
`paid` charged, `refused` refused, `signed out`, `nothing` found, `api key`
billed by one, `stuck` never ends.

With `FAKE_CLAUDE_LOG`, each such request adds a line to that file: its process,
process group, model and the pi-claude-code variables it got.

In a session, control requests (initialize, get_settings, get_usage,
get_context_usage) get the recorded answers under their request ids. What `initialize` brings (the MCP servers,
what's added to its prompt) counts as given at launch. The conversation is kept as Claude Code keeps it, in
`~/.claude/projects`, for the adapter to read and to go back in (`--resume-session-at`).
As Claude Code, it has MCP servers besides the given ones: its account's
connector (`claude.ai Demo`), unless started with `--strict-mcp-config`, and
those of its own files (the user's and this folder's in `~/.claude.json`, and
`.mcp.json` here), unless strict, given one of the same name, or denied by
name in `--settings` (`deniedMcpServers`).

Each user message plays a recorded turn picked by a word in it:

    tool, permission   a Bash call that asks for permission (tool.jsonl)
    question           an AskUserQuestion (question.jsonl)
    questions          the same asking two questions (QUESTIONS), its reply
                       "Answers: <question>=<answer>; …" with what the app answered
    thinking, subagent, error, limit, edit   the fixture of that name; with
                       `briefly`, the limit resets in 2 s rather than an hour
    refresh            oauth-refresh-race.jsonl: the turn fails once on Claude Code's sign-in
                       refresh race, and the app's go-on message after it (it says "sign-in
                       error") gets "Back at it."; with `always`, every turn fails so
    spend limit        spend-limit.jsonl: a member's own spend limit refuses the turn,
                       and every turn of the session after it for an hour, even "Your
                       usage limit has reset"; usage reads say the 5-hour window is
                       used up, with usage credits that look as if they paid
    narrate            two Bash calls of 1 s, NARRATED[0], one call, NARRATED[1], two
                       calls, then "The build passes."; with `hold`, its last call takes 30 s
    slow               a reply streamed a word every 0.4 s, for Stop and the queue
    busy               a Bash call of 20 s, then one of 4 s, then "Done.", and
                       "Noted: <…>" with the messages it took in meanwhile; with
                       `until stopped`, it stays busy until interrupted
    background job     starts a command in the background and ends its turn with
                       "Started the job."; 2 s later the command ends and it goes
                       on by itself, as Claude Code does, with no message: a reply
                       "The job passed, going on: step 1. … step 30." a word every 0.3 s;
                       with `background job until <file>`, it ends once the file is there;
                       with `then check`, what it does by itself is instead a call, words,
                       another call and "The job passed.";
                       with `leaving a command`, it also starts one in a session of its
                       own, as Claude Code's shells are, its pid in `left-command.pid`
    fills              the reply "OK: <the message>", and from then on the session
                       reports just over 150,000 tokens (a bot's session then hands over
                       to a fresh one); with `gradually`, it writes its handoff a word
                       every 1.5 s; with `badly`, its handoff fails (error.jsonl);
                       with `until stopped`, its handoff waits for an interrupt
    whoami             the reply "I am <name>.", the bot its system prompt says it is,
                       or "I am nobody's bot."
    whatwassaid        the reply "You said: <message> / <message>.", the user's messages before it in the
                       conversation as it stands, without those taken back
    whereami           the reply "I am in <folder>.", the folder the session runs in
    Squash-merge <branch> into <base> … pull_request "<id>" or task_complete with id "<id>"
                       (an approved review's answer, ar_tasks::sync::merge_instructions)
                       it merges the branch into the base branch as one commit in
                       its folder and reports the commit with Agent Hub's
                       pull_request_review tool: the reply "Merged as <commit>. <the
                       tool's answer>", or "Couldn't merge: <why>" (it doesn't
                       merge a branch with `conflict` in its name; with `late` in
                       it, it reports only once the app has seen the merge itself)
    whichservers       the reply "Servers: <names>; connectors: on; own: none.": the
                       servers of --mcp-config, whether its account's connectors are
                       loaded (on, off), and the servers of its own files it loaded,
                       then for each given one with environment variables or headers
                       "<server>: <NAME>=<value>, …", the values as its process has them;
                       given Agent Hub's gateway, "Behind the gateway: <names>." too
    findtool <query>   searches the user's MCP servers through Agent Hub's gateway
                       (`tool_search`, which it starts as Claude Code would): the reply
                       "Found: <server>.<tool>, …. <server> says: <its instructions>"
    calltool <server> <tool> <text>   calls that tool with `{"text": <text>}` through
                       the gateway (`tool_call`), asking permission first as Claude Code
                       does, for `mcp__gateway__tool_call`: the reply "Called: <answer>"
    hubtool <tool> <arguments>   calls that tool of Agent Hub's own server with the arguments (JSON,
                       whatever follows it): the reply "Hub: <answer>"
    make a trial bot   calls bot_create with starting instructions, then thread_send with
                       the returned thread id, and says whether the message was sent
    whichsetup         the reply "Model: <--model>; mode: <--permission-mode>; prompt: its own.",
                       "default" for what it wasn't given, and "more" for its prompt when the app
                       added to it (--append-system-prompt, --agents)
    Plan for <ticket>: <title> …   a ticket's planner (what Agent Hub starts for a ticket moved to
                       Planning), and each message to it after (a plan sent back, an owner's
                       comment, "is in Planning again"): it writes the next version of the ticket's
                       Plan with Agent Hub's task_plan, "Plan v<n> of <ticket>: …", and replies
                       "Wrote plan v<n> of <ticket>."; `nowrite` in the ticket's purpose has it reply
                       without writing
    anything else     the reply "OK: <the message>"

Asked to continue a turn cut short by its usage limit, it replies "Back at it."

Asked to hand over to a fresh session (a bot whose session is full), it replies
"Carry on: watch the index.", which the fresh session gets as its first message.

A worker's request forwarded to its bot gets the reply "Noted.", whatever it
holds, unless it holds "escalate": then the bot asks the user (question.jsonl).

Agent Hub's handoff of a thread another agent started (a thread continued
with Claude) gets the reply "Carrying on after <that agent>. Already done, not
redone: <what that agent said last>", whatever words it holds.

A permission or a question waits for the app's answer before the turn goes
on; a denied one ends with the tool's error and "Understood, I won't run it."
An interrupt (Stop) ends the turn at once. Keep these words out of messages
meant only as plain replies.

A message sent during a turn with a uuid, as the app sends one into a turn,
is queued, as Claude Code 2.1.335 does: reported by `command_lifecycle`
lines, taken in once the running tool call ends, or else as a turn of its
own after the turn, and given back by `cancel_async_message` until then.
"""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import select
import sqlite3
import subprocess
import sys
import time
import uuid

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VERSION = os.environ.get("AR_FAKE_CLAUDE_VERSION", "2.1.332")
FIXTURES = os.environ.get("AR_FAKE_CLAUDE_FIXTURES", os.path.join(ROOT, "crates/ar-claude/tests/fixtures", VERSION))
# How Agent Hub's message forwarding a worker's request to its bot begins (ar_tools::threads::FORWARDED).
FORWARDED = "A thread working for you waits on you."
# How Agent Hub's first message to a ticket's planner begins (ar_tasks::sync::planner_message), and what
# the messages after it say: a plan sent back, or an owner's answer (ar_tasks::sync).
PLANNER = "Plan for "
PLANNER_AGAIN = ("was sent back by", "whose plan waits on them", "is in Planning again")

# What opens the restart message's account of questions the user answered after the restart.
HELD_NOTE = "Don't ask them again:"
# What the `questions` turn asks: one question that takes one answer, then one that takes any.
QUESTIONS = [
    {"question": "Which color should the theme use?", "header": "Color", "multiSelect": False,
     "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Calm"}]},
    {"question": "Which platforms should it run on?", "header": "Platforms", "multiSelect": True,
     "options": [{"label": "Linux"}, {"label": "macOS"}, {"label": "Windows"}]},
]
# How Agent Hub's request to a bot to hand over to a fresh session begins (ar_store::bots::HANDOFF_REQUEST).
HANDOFF_REQUEST = "Agent Hub: your session is about to give way to a fresh one"
# The note Agent Hub sends with a continuation or queued work after a usage reset.
LIMIT_RESET = "Your usage limit has reset."
# How Agent Hub's handoff to the agent that carries a thread on begins (ar_agents::handoff::CONTINUATION).
CONTINUATION = "Agent Hub: you're continuing work that"
# What the `narrate` turn says between its tool calls.
NARRATED = ["The build is running in a clean worktree.",
            "The first build hit my 10-minute limit, so I'm running it again."]
TURNS = {"permission": "tool", "tool": "tool", "question": "question", "thinking": "thinking",
         "subagent": "subagent", "error": "error", "limit": "limit", "edit": "mcp-edit"}


# What the `status-for-bot` turn says.
STATUS = ("**Checked:** the index is ready.\n\n- Read `README.md`.\n- Compared the current branch.\n- Ran the checks."
          "\n\nThe full report is in the worker thread.")
# What the `serveit` turn starts through Agent Hub's process_start, as an agent would: a small server.
WEB_SERVER = {"command": "python3 -u -m http.server 0 --bind 127.0.0.1", "name": "web"}


def load(name):
    with open(os.path.join(FIXTURES, f"{name}.jsonl"), encoding="utf-8") as lines:
        return [json.loads(line) for line in lines if line.strip()]


def answers():
    """The recorded answers to control requests, by their subtype's request id."""
    found = {}
    for name in ("reply", "usage"):
        for line in load(name):
            if line.get("type") == "control_response":
                found[line["response"]["request_id"]] = line["response"]
    # A newer CLI offers a model more.
    newer = os.environ.get("AR_FAKE_CLAUDE_NEW_MODEL")
    if newer:
        models = found["initialize"]["response"]["models"]
        models.append({**models[1], "value": "newer", "resolvedModel": "claude-newer", "displayName": newer})
    return found


class Session:
    def __init__(self, args):
        given = lambda flag: args[args.index(flag) + 1] if flag in args else None
        self.resumed = "--resume" in args
        self.id = given("--resume") or given("--session-id") or str(uuid.uuid4())
        self.cwd = os.getcwd()
        self.transcript = Transcript(self.id, self.cwd, given("--resume-session-at"))
        # The bot the session's system prompt says it is (ar_store::bots::bot_prompt), if any.
        self.prompt = given("--append-system-prompt") or ""
        self.answers = answers()
        state = os.environ.get("XDG_STATE_HOME")
        self.limit_file = Path(state) / "fake-claude-limit" if state else None
        # Set by a message with `spend limit`: until then, the session refuses every turn
        # (spend-limit.jsonl). The file has the usage reads say so too.
        self.spend_file = Path(state) / "fake-claude-spend" if state else None
        self.spend_until = 0
        # Set by a message with `refresh`: whether the refresh race already failed a turn, and whether
        # every turn fails on it (`refresh always`).
        self.refresh_failed = False
        self.refresh_always = False
        # The servers it was given at launch: a file's, or the JSON itself.
        servers = given("--mcp-config") or "{}"
        if not servers.lstrip().startswith("{"):
            servers = Path(servers).read_text()
        self.servers = json.loads(servers).get("mcpServers", {})
        self.strict = "--strict-mcp-config" in args
        # The model, mode and subagents it was started with, and the model it was switched to.
        self.model, self.mode, self.agents = given("--model"), given("--permission-mode"), "--agents" in args
        # The settings of the launch: the same, a file's or the JSON itself.
        settings = args[args.index("--settings") + 1] if "--settings" in args else "{}"
        if not settings.lstrip().startswith("{"):
            settings = Path(settings).read_text()
        self.denied_servers = {entry.get("serverName") for entry in json.loads(settings).get("deniedMcpServers", [])}
        # The versions it wrote of the plans it was asked for, as a planner, by ticket.
        self.plans = {}
        # Set by a message with `limit` and `briefly`: the limit resets in 2 s rather than an hour.
        self.brief_limit = False
        self.buffer = b""
        self.pending = []
        self.state = "idle"
        # Messages sent during the turn with a uuid, until taken in.
        self.queued = []
        # Set by a message with `fills`: the context is over the bot rollover threshold.
        self.full = False
        # Seconds between the words of the handoff, or None to wait for an interrupt.
        self.handoff_pause = 0.01
        # Set by a message with `fills` and `badly`: the handoff ends in an error.
        self.handoff_fails = False

    @property
    def bot(self):
        named = re.search(r"You are (.+?), a bot in Agent Hub", self.prompt)
        return named.group(1) if named else None

    @property
    def setup(self):
        return (f"Model: {self.model or 'default'}; mode: {self.mode or 'default'}; "
                f"prompt: {'more' if self.prompt or self.agents else 'its own'}.")

    def emit(self, line):
        if line.get("type") == "result":
            # What the recordings leave out and the SDK counts on.
            usage = {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0,
                     "cache_creation_input_tokens": 0}
            line = {"usage": usage, "modelUsage": {}, "total_cost_usd": 0, "duration_ms": 1, "duration_api_ms": 1,
                    "num_turns": 1, "permission_denials": [], "uuid": str(uuid.uuid4()), **line}
        if self.full:
            fill(line)
        if line.get("type") in ("assistant", "user") and not line.get("parent_tool_use_id"):
            # The recorded ones are the same each time.
            line = {**line, "uuid": str(uuid.uuid4())}
            if line["type"] == "assistant":
                line["message"] = {"id": f"msg_{uuid.uuid4().hex}", "type": "message", "model": "claude-opus-5-5",
                                   "usage": {"input_tokens": 1, "output_tokens": 1}, **line["message"]}
            self.transcript.add(line)
        sys.stdout.write(json.dumps(line) + "\n")
        sys.stdout.flush()

    def read_line(self, timeout, pending=True):
        """The next line from the app, or None after `timeout` seconds (None waits until a line arrives).
        EOF ends the session.
        Without `pending`, as during a turn, only what the app sends next: what arrived
        earlier in the turn (`self.pending`) waits for the turn to end."""
        if pending and self.pending:
            return self.pending.pop(0)
        deadline = None if timeout is None else time.time() + timeout
        while b"\n" not in self.buffer:
            left = None if deadline is None else deadline - time.time()
            if left is not None and left <= 0:
                return None
            ready, _, _ = select.select([sys.stdin], [], [], left)
            if not ready:
                return None
            chunk = os.read(sys.stdin.fileno(), 65536)
            if not chunk:
                sys.exit(0)
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line) if line.strip() else self.read_line(timeout, pending)

    def lifecycle(self, message, state):
        self.emit({"type": "command_lifecycle", "command_uuid": message["uuid"], "state": state,
                   "uuid": str(uuid.uuid4()), "session_id": self.id})

    def arrived(self, line):
        """A message sent during the turn: queued if it has a uuid, else played after the turn."""
        if line.get("type") == "user" and line.get("uuid"):
            self.queued.append(line)
            self.lifecycle(line, "queued")
        else:
            self.pending.append(line)

    def take_in(self):
        """Takes in the queued messages, as at the end of a tool call; returns their texts."""
        taken, self.queued = self.queued, []
        for message in taken:
            self.lifecycle(message, "started")
        return [text_of(message) for message in taken]

    def own_servers(self):
        """The servers of its own files that it loads besides the given ones, by name."""
        if self.strict:
            return []

        def read(path):
            try:
                return json.loads(path.read_text())
            except (OSError, ValueError):
                return {}

        state = read(Path.home() / ".claude.json")
        names = set(state.get("mcpServers", {}))
        for folder, project in state.get("projects", {}).items():
            if os.path.realpath(folder) == os.path.realpath(self.cwd):
                names |= set(project.get("mcpServers", {}))
        names |= set(read(Path(self.cwd) / ".mcp.json").get("mcpServers", {}))
        return sorted(names - set(self.servers) - self.denied_servers)

    def call_tool(self, tool, arguments):
        """Calls `tool` of the tool server Agent Hub gave the session; its answer."""
        server = next((server for server in self.servers.values() if "--mcp-tools" in server.get("args", [])), None)
        if server is None:
            return "Agent Hub gave no tools."
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}},
        ]
        done = subprocess.run([server["command"], *server["args"]], capture_output=True, text=True, timeout=60,
                              input="".join(json.dumps(request) + "\n" for request in requests),
                              env={**os.environ, **server.get("env", {})})
        for line in done.stdout.splitlines():
            answer = json.loads(line) if line.strip() else {}
            if answer.get("id") == 2:
                return "".join(part.get("text", "") for part in answer.get("result", {}).get("content", []))
        return done.stderr.strip() or "No answer."

    def gateway(self):
        """The gateway Agent Hub gave the session (the user's MCP servers are behind it), if any."""
        return next((server for server in self.servers.values() if "--mcp-gateway" in server.get("args", [])), None)

    def through_gateway(self, tool, arguments):
        """Calls `tool` of the gateway, started as Claude Code starts a server (the variables its
        configuration names filled in from the session's own); its answer's text."""
        server = self.gateway()
        if server is None:
            return "Agent Hub gave no gateway."

        def value(text):
            return re.sub(r"\$\{(\w+)\}", lambda found: os.environ.get(found.group(1), ""), text)
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}},
        ]
        env = {**os.environ, **{name: value(text) for name, text in server.get("env", {}).items()}}
        done = subprocess.run([server["command"], *server["args"]], capture_output=True, text=True, timeout=60,
                              input="".join(json.dumps(request) + "\n" for request in requests), env=env)
        for line in done.stdout.splitlines():
            answer = json.loads(line) if line.strip() else {}
            if answer.get("id") == 2:
                return "".join(part.get("text", "") for part in answer.get("result", {}).get("content", []))
        return done.stderr.strip() or "No answer."

    def tool_use(self, tool_id, name, arguments):
        self.emit({"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": tool_id, "name": name, "input": arguments}]},
            "parent_tool_use_id": None, "session_id": self.id, "uuid": str(uuid.uuid4())})

    def tool_result(self, tool_id, text):
        self.emit({"type": "user", "message": {"role": "user", "content": [
            {"tool_use_id": tool_id, "type": "tool_result", "content": text, "is_error": False}]},
            "parent_tool_use_id": None, "session_id": self.id, "uuid": str(uuid.uuid4())})

    def find_tool(self, query):
        """Searches the user's MCP servers through the gateway, which Claude Code doesn't ask
        about (the app allows it at launch); the reply says what was found."""
        tool_id = f"toolu_search_{uuid.uuid4().hex[:8]}"
        self.tool_use(tool_id, "mcp__gateway__tool_search", {"query": query})
        answer = self.through_gateway("tool_search", {"query": query})
        self.tool_result(tool_id, answer)
        try:
            found = json.loads(answer)
        except ValueError:
            return self.reply(answer.split(), 0.01)
        names = [f"{server['server']}.{tool['tool']}" for server in found.get("servers", []) for tool in server["tools"]]
        said = "Found: " + (", ".join(names) or "nothing") + "."
        for server in found.get("servers", []):
            if server.get("instructions"):
                said += f" {server['server']} says: {server['instructions']}"
        for server in found.get("unavailable", []):
            said += f" {server['server']} is unavailable."
        return self.reply(said.split(), 0.01)

    def call_through(self, server, tool, arguments):
        """Calls a tool of one of the user's MCP servers through the gateway, asking first as
        Claude Code does: about the gateway's own tool, suggesting a rule for the whole of it."""
        tool_id = f"toolu_call_{uuid.uuid4().hex[:8]}"
        given = {"server": server, "tool": tool, "arguments": arguments}
        self.tool_use(tool_id, "mcp__gateway__tool_call", given)
        request = {"type": "control_request", "request_id": str(uuid.uuid4()), "request": {
            "subtype": "can_use_tool", "tool_name": "mcp__gateway__tool_call", "input": given, "tool_use_id": tool_id,
            "permission_suggestions": [{"type": "addRules", "behavior": "allow", "destination": "localSettings",
                                        "rules": [{"toolName": "mcp__gateway__tool_call"}]}]}}
        self.emit(request)
        answer = self.wait_for(request["request_id"])
        if answer is None:
            return self.end()
        decision = answer.get("response", {}).get("response", {})
        if decision.get("behavior") == "deny":
            return self.denied(request)
        said = self.through_gateway("tool_call", decision.get("updatedInput", {}))
        self.tool_result(tool_id, said)
        return self.reply(("Called: " + said).split(), 0.01)

    def squash(self, branch, base, review, ticket):
        """Merges `branch` into `base` as one commit and reports it."""
        folder = self.cwd

        def git(*args):
            identity = ["-c", "user.name=Demo", "-c", "user.email=demo@example.com"]
            done = subprocess.run(["git", *identity, *args], cwd=folder, capture_output=True, text=True, check=True)
            return done.stdout.strip()
        if "conflict" in branch:
            return f"Couldn't merge: {branch} doesn't apply to {base}."
        try:
            folder = Path(git("rev-parse", "--path-format=absolute", "--git-common-dir")).parent
            # Only ever in a check-ui fixture, never the operator's own repo.
            fixture = Path(os.environ["XDG_DATA_HOME"]).resolve().parents[1]
            if not folder.resolve().is_relative_to(fixture):
                return f"Couldn't merge: {folder} is outside the check-ui fixture {fixture}."
            git("checkout", "-q", base)
            git("merge", "--squash", "-q", branch)
            git("commit", "-qm", f"Merge the work of {branch}")
            commit = git("rev-parse", "HEAD")
        except subprocess.CalledProcessError as err:
            return f"Couldn't merge: {err.stderr.strip()}"
        if review and "late" in branch:
            # Says so only once Agent Hub has seen the merge on its own and closed the review.
            self.until_merged(review)
        if review:
            answer = self.call_tool("pull_request_review", {"pull_request": review, "verdict": "merged", "commit": commit})
            return f"Merged as {commit[:7]}. {answer}"
        return self.call_tool("task_complete", {"id": ticket, "commit": commit})

    def until_merged(self, review):
        """Waits (up to 30 s) for the app's data to have `review` merged."""
        hub = Path(os.environ["XDG_DATA_HOME"]) / "agent-hub" / "hub.db"
        stored = "r" + re.sub(r"\D", "", review)  # PR-3 is r3 in the store
        deadline = time.time() + 30
        while time.time() < deadline:
            with sqlite3.connect(f"file:{hub}?mode=ro", uri=True) as db:
                merged = db.execute("SELECT json_extract(body, '$.request.merged') FROM entities "
                                    "WHERE kind = 'review' AND id = ?", (stored,)).fetchone()
            if merged and merged[0]:
                return
            time.sleep(0.1)

    def which_servers(self):
        """The servers it was given and their values, as its process has them."""
        def value(text):
            return re.sub(r"\$\{(\w+)\}", lambda found: os.environ.get(found.group(1), "<unset>"), text)

        said = "Servers: " + ", ".join(sorted(self.servers))
        said += "; connectors: " + ("off" if self.strict else "on")
        said += "; own: " + (", ".join(self.own_servers()) or "none") + "."
        gateway = self.gateway()
        if gateway:
            behind = json.loads(gateway["args"][gateway["args"].index("--mcp-gateway") + 1])["servers"]
            said += " Behind the gateway: " + ", ".join(server["name"] for server in behind) + "."
        for name in sorted(self.servers):
            values = {**self.servers[name].get("env", {}), **self.servers[name].get("headers", {})}
            values.pop("AGENT_HUB_APP_SOCKET", None)  # where the app is, not a value to show
            if values:
                said += f" {name}: " + ", ".join(f"{key}={value(text)}" for key, text in sorted(values.items())) + "."
        return said

    def answer(self, request):
        """Answers a control request; True if it was an interrupt."""
        request_id = request.get("request_id")
        subtype = request.get("request", {}).get("subtype")
        if subtype == "initialize":
            self.servers = request["request"].get("mcpServers") or self.servers
            self.prompt = request["request"].get("appendSystemPrompt") or self.prompt
        elif subtype == "set_model":
            self.model = request["request"].get("model")
        elif subtype == "set_permission_mode":
            self.mode = request["request"].get("mode")
        elif subtype == "interrupt" and request["request"].get("cancel_queued"):
            for message in self.queued:
                self.lifecycle(message, "cancelled")
            self.queued = []
        if subtype == "cancel_async_message":
            wanted = request["request"].get("message_uuid")
            found = next((message for message in self.queued if message["uuid"] == wanted), None)
            if found:
                self.queued.remove(found)
                self.lifecycle(found, "cancelled")
            response = {"cancelled": True, "message_uuid": wanted} if found else {"cancelled": False}
            self.emit({"type": "control_response",
                       "response": {"subtype": "success", "request_id": request_id, "response": response}})
            return False
        key = {"get_settings": "settings", "get_context_usage": "context", "get_usage": "usage"}.get(subtype, subtype)
        recorded = self.answers.get(key, {"subtype": "success", "response": {}})
        if key == "usage" and self.limit_file and self.limit_file.exists():
            reset = int(self.limit_file.read_text())
            if reset > time.time():
                limits = recorded["response"]["rate_limits"]
                limits["five_hour"]["utilization"] = 100
                limits["five_hour"]["resets_at"] = datetime.fromtimestamp(reset, timezone.utc).isoformat()
                limits["extra_usage"]["is_enabled"] = False
        # A member's own spend limit: the window is used up, the credits look as if they paid.
        if key == "usage" and self.spend_file and self.spend_file.exists():
            reset = int(self.spend_file.read_text())
            if reset > time.time():
                limits = recorded["response"]["rate_limits"]
                limits["five_hour"]["utilization"] = 100
                limits["five_hour"]["resets_at"] = datetime.fromtimestamp(reset, timezone.utc).isoformat()
        if key == "context" and self.full:
            usage = dict(recorded["response"])
            usage["totalTokens"] = 150_001
            usage["maxTokens"] = 400_000
            usage["percentage"] = 37.5
            recorded = {**recorded, "response": usage}
        if subtype == "initialize":
            # That it took what came with the request, which the SDK asks of it.
            taken = {"claude_code_version": VERSION, "hooks_applied": True, "mcp_servers_applied": True}
            recorded = {**recorded, "response": {**recorded["response"], **taken}}
        self.emit({"type": "control_response", "response": {**recorded, "request_id": request_id}})
        return subtype == "interrupt"

    def wait_for(self, request_id):
        """Waits for the app's answer to our control request `request_id`, answering its own meanwhile."""
        while True:
            line = self.read_line(3600, pending=False)
            if line is None:
                continue
            if line.get("type") == "control_response" and line.get("response", {}).get("request_id") == request_id:
                return line
            if line.get("type") == "control_request":
                if self.answer(line):
                    return None
            else:
                self.arrived(line)

    def interrupted(self, pause):
        """Waits for an interrupt, for up to `pause` seconds if given, answering other requests."""
        deadline = None if pause is None else time.time() + pause
        while True:
            left = None if deadline is None else max(0, deadline - time.time())
            line = self.read_line(left, pending=False)
            if line is None:
                return False
            if line.get("type") == "control_request":
                if self.answer(line):
                    return True
            else:
                self.arrived(line)

    def own(self, line, recorded_id):
        text = json.dumps(line).replace(recorded_id, self.id) if recorded_id else json.dumps(line)
        line = json.loads(text)
        if line.get("type") == "system" and line.get("subtype") == "init":
            line["cwd"] = self.cwd
        return line

    def end(self, text="Stopped."):
        self.emit({"type": "result", "subtype": "success", "is_error": False, "result": text,
                   "session_id": self.id, "stop_reason": "end_turn"})
        self.is_now("idle")

    def replay(self, name, fresh_requests=False):
        lines = load(name)
        if fresh_requests:
            # Give reissued requests and their tool calls fresh ids, as a new CLI process does.
            for line in lines:
                if line.get("type") == "control_request":
                    for previous in (line["request_id"], line["request"]["tool_use_id"]):
                        replacement = str(uuid.uuid4())
                        lines = [json.loads(json.dumps(entry).replace(previous, replacement)) for entry in lines]
        if name == "limit":
            reset = int(time.time()) + (2 if self.brief_limit else 3600)
            if self.limit_file:
                self.limit_file.write_text(str(reset))
            lines = [json.loads(json.dumps(line).replace("1796144400", str(reset))) for line in lines]
        if name == "spend-limit":
            if self.spend_until <= time.time():
                self.spend_until = int(time.time()) + 3600
                if self.spend_file:
                    self.spend_file.write_text(str(self.spend_until))
            lines = [json.loads(json.dumps(line).replace("1796649000", str(self.spend_until))) for line in lines]
        recorded = next((line.get("session_id") for line in lines if line.get("session_id")), None)
        for line in lines:
            if line.get("type") == "control_response":
                continue
            line = self.own(line, recorded)
            self.emit(line)
            if line.get("type") == "control_request":
                answer = self.wait_for(line["request_id"])
                if answer is None:
                    return self.end()
                behavior = answer.get("response", {}).get("response", {}).get("behavior")
                if behavior == "deny":
                    return self.denied(line)
            elif self.interrupted(0.02):
                return self.end()
        return None

    def questions(self):
        """question.jsonl's turn asking QUESTIONS instead of its one: the tool's result and the reply
        then say what the app answered, "Answers: <question>=<answer>; …"."""
        lines = [line for line in load("question")
                 if line.get("event", {}).get("delta", {}).get("type") != "input_json_delta"]
        # Fresh ids for the request and its tool call each time, as each question asked has.
        for line in [line for line in lines if line.get("type") == "control_request"]:
            for previous in (line["request_id"], line["request"]["tool_use_id"]):
                replacement = str(uuid.uuid4())
                lines = [json.loads(json.dumps(entry).replace(previous, replacement)) for entry in lines]
        recorded = next((line.get("session_id") for line in lines if line.get("session_id")), None)
        summary = None
        for line in lines:
            if line.get("type") == "control_response":
                continue
            line = self.own(line, recorded)
            if line.get("type") == "control_request":
                line["request"]["input"] = {"questions": QUESTIONS}
            elif line.get("type") == "assistant":
                for block in line["message"]["content"]:
                    if block.get("type") == "tool_use":
                        block["input"] = {"questions": QUESTIONS}
                    elif block.get("type") == "text" and summary:
                        block["text"] = summary
            elif summary and line.get("type") == "user":
                content = line["message"]["content"][0]
                content["content"] = f"Your questions have been answered: {summary}"
                line.pop("tool_use_result", None)
            elif summary and line.get("event", {}).get("delta", {}).get("type") == "text_delta":
                line["event"]["delta"]["text"] = summary
            elif summary and isinstance(line.get("result"), str):
                line["result"] = summary
            self.emit(line)
            if line.get("type") == "control_request":
                answer = self.wait_for(line["request_id"])
                if answer is None:
                    return self.end()
                decision = answer.get("response", {}).get("response", {})
                if decision.get("behavior") == "deny":
                    return self.denied(line)
                answers = decision.get("updatedInput", {}).get("answers", {})
                summary = "Answers: " + "; ".join(f"{question}={given}" for question, given in answers.items())
            elif self.interrupted(0.02):
                return self.end()
        return None

    def held_answers(self, text):
        """What the restart message says the user decided on the questions held through the restart
        (`- "<question>": {"picked": [...], "typed": "..."}`), as questions() reports it."""
        given = []
        for line in text.split(HELD_NOTE, 1)[1].splitlines():
            if not line.startswith("- "):
                continue
            question, end = json.JSONDecoder().raw_decode(line[2:])
            answer = json.loads(line[2 + end:].lstrip(": ")) or {}
            parts = [part.strip() for part in [*answer.get("picked", []), answer.get("typed", "")] if part.strip()]
            given.append(f"{question}={', '.join(parts)}")
        return "Answers: " + "; ".join(given)

    def denied(self, request):
        """The rest of a turn whose tool the app denied: the tool's error, then a short reply."""
        tool_id = request.get("request", {}).get("tool_use_id") or "toolu_denied"
        self.emit({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": tool_id, "is_error": True,
             "content": "The user doesn't want to proceed with this tool use."}]},
            "parent_tool_use_id": None, "session_id": self.id})
        return self.reply(["Understood,", "I", "won't", "run", "it."], 0.01)

    def say(self, text):
        """A message of the agent's own between its tool calls, streamed as Claude Code does."""
        for event in ({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
                      {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
                      {"type": "content_block_stop", "index": 0}):
            self.emit({"type": "stream_event", "event": event, "session_id": self.id, "parent_tool_use_id": None,
                       "uuid": str(uuid.uuid4())})
        self.emit({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
                   "parent_tool_use_id": None, "session_id": self.id, "uuid": str(uuid.uuid4())})

    def work(self, *steps, multiline=False):
        """A Bash call of each of `steps` that is a number of seconds, and the agent's words for
        each that is a text, taking in what was sent meanwhile as each call ends, as Claude Code
        does; returns the texts taken in, or None if stopped."""
        taken = []
        number = 0
        for step in steps:
            if isinstance(step, str):
                self.say(step)
                continue
            number += 1
            tool_id = f"toolu_fake_{number}_{uuid.uuid4().hex[:8]}"
            command = f"sleep {step}"
            if multiline:
                command += "\nprintf 'Step complete'"
            self.emit({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": tool_id, "name": "Bash",
                 "input": {"command": command, "description": f"Step {number}"}}]},
                "parent_tool_use_id": None, "session_id": self.id, "uuid": str(uuid.uuid4())})
            if self.interrupted(step):
                return None
            self.emit({"type": "user", "message": {"role": "user", "content": [
                {"tool_use_id": tool_id, "type": "tool_result", "content": f"step {number} done", "is_error": False}]},
                "parent_tool_use_id": None, "session_id": self.id, "uuid": str(uuid.uuid4())})
            taken += self.take_in()
        return taken

    def reply(self, words, pause, work=None, *, multiline=False):
        """A reply of `words`, from reply.jsonl's shape; after `work` (durations of tool calls and
        the agent's words between them), if given."""
        lines = load("reply")
        recorded = next((line.get("session_id") for line in lines if line.get("session_id")), None)
        for line in lines:
            if line.get("type") == "control_response":
                continue
            line = self.own(line, recorded)
            if work and line.get("type") == "stream_event":
                taken = self.work(*work, multiline=multiline)
                if taken is None:
                    return self.end()
                if taken:
                    words = words + ["Noted:"] + " / ".join(taken).split()
                work = None
            event = line.get("event", {})
            if event.get("type") == "content_block_delta":
                for index, word in enumerate(words):
                    event["delta"]["text"] = word if index == 0 else " " + word
                    self.emit(line)
                    if self.interrupted(pause):
                        return self.end()
                continue
            if line.get("type") == "assistant":
                line["message"]["content"] = [{"type": "text", "text": " ".join(words)}]
            if "result" in line and isinstance(line["result"], str):
                line["result"] = " ".join(words)
            self.emit(line)
        return None

    def background_job(self, gate=None, leave=False, check=False):
        """A turn that leaves a command running in the background, and the turn the agent
        takes by itself when it ends, with no message to start it. The job ends after 2 s,
        or once the file `gate` is there."""
        task, tool = f"bg_{uuid.uuid4().hex[:8]}", f"toolu_job_{uuid.uuid4().hex[:8]}"

        def system(subtype, **more):
            self.emit({"type": "system", "subtype": subtype, **more, "session_id": self.id, "uuid": str(uuid.uuid4())})

        about = {"task_id": task, "task_type": "local_bash", "description": "The job"}
        self.tool_use(tool, "Bash", {"command": "the-job", "description": "The job", "run_in_background": True})
        system("background_tasks_changed", tasks=[about])
        system("task_started", **about, tool_use_id=tool, is_backgrounded=True)
        self.tool_result(tool, f"Command running in background with ID: {task}.")
        if leave:
            command = subprocess.Popen(["sleep", "300"], start_new_session=True, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            Path(self.cwd, "left-command.pid").write_text(str(command.pid))
        self.reply(["Started", "the", "job."], 0.01)
        self.is_now("idle")
        if self.interrupted(0 if gate else 2):
            return None
        while gate and not os.path.exists(gate):
            if self.interrupted(0.1):
                return None
        system("task_updated", task_id=task, patch={"status": "completed"})
        system("task_notification", task_id=task, tool_use_id=tool, status="completed", summary="passed")
        system("background_tasks_changed", tasks=[])
        self.is_now("running")
        if check:
            return self.reply(["The", "job", "passed."], 0.01, work=(1, "Checking its output.", 1))
        return self.reply(["The", "job", "passed,", "going", "on:"] + [f"step {n}." for n in range(1, 31)], 0.3)

    def is_now(self, state):
        if self.state != state:
            self.state = state
            self.emit({"type": "system", "subtype": "session_state_changed", "state": state, "session_id": self.id,
                       "uuid": str(uuid.uuid4())})

    def turn(self, message):
        self.is_now("running")
        self.transcript.add(message)
        self.play(message)
        if message.get("uuid"):
            self.lifecycle(message, "completed")
        self.is_now("idle")

    def play(self, message):
        text, asked, reset = what_is_asked(text_of(message))
        lowered = asked.lower()
        # Whatever words the chat it quotes has.
        if text.startswith(CONTINUATION):
            return self.reply(carried_on(text).split(), 0.01)
        if quiet := quiet_review(asked):
            review, falls_back = quiet
            self.say("I am checking the work on AH-1.")
            if falls_back:
                return self.reply([f"I couldn't post an answer on Review {review}."], 0.01, work=(0.01,))
            # Keep the turn open while the test looks at the chat and opens the row.
            gate = Path(os.environ["XDG_DATA_HOME"], "finish-quiet-review")
            until = time.monotonic() + 40
            while not gate.exists() and time.monotonic() < until:
                if self.interrupted(0.1):
                    return self.end()
            tool_id = f"toolu_{uuid.uuid4().hex}"
            tool = "pull_request_comment"
            arguments = {"pull_request": review, "text": "The answer belongs here."}
            self.tool_use(tool_id, "mcp__agent-hub__" + tool, arguments)
            result = self.call_tool(tool, arguments)
            self.tool_result(tool_id, result)
            assert f"Commented on pull request {review}" in result, result
            # Even if the agent forgets NO_REPLY, the answer was posted.
            return self.reply([f"I posted the answer on pull request {review}."], 0.01)
        if "spend limit" in lowered or self.spend_until > time.time():
            return self.replay("spend-limit")
        sign_in = "sign-in error" in lowered
        if "refresh" in lowered or (sign_in and self.refresh_failed):
            if "always" in lowered:
                self.refresh_always = True
            if self.refresh_always or not self.refresh_failed:
                self.refresh_failed = True
                return self.replay("oauth-refresh-race")
            if sign_in:
                return self.reply(["Back", "at", "it."], 0.01)
        if to_planner(text):
            return self.plan(text)
        if "Reply from thread " in text and "**Checked:** the index is ready." in text:
            return self.reply(["Noted."], 0.01)
        if merge := merge_asked(text):
            return self.reply(self.squash(*merge).split(), 0.01)
        if "status-for-bot" in lowered:
            return self.reply([STATUS], 0.01)
        # What a bot's worker asks it: noted, unless the bot is to bring it to the user.
        if FORWARDED in text:
            return self.replay("question") if "escalate" in lowered else self.reply(["Noted."], 0.01)
        if text.startswith(HANDOFF_REQUEST):
            if self.handoff_fails:
                return self.replay("error")
            gate = os.environ.get("AR_TEST_HANDOFF_GATE")
            while gate and not os.path.exists(gate):
                if self.interrupted(0.1):
                    return self.end()
            return self.reply(["Carry", "on:", "watch", "the", "index."], self.handoff_pause)
        if "fills" in lowered:
            self.full = True
            self.handoff_fails = "badly" in lowered
            if "until stopped" in lowered:
                self.handoff_pause = None
            elif "gradually" in lowered:
                self.handoff_pause = 1.5
        if "whatwassaid" in lowered:
            return self.reply(("You said: " + " / ".join(self.transcript.said()[:-1]) + ".").split(), 0.01)
        if "whereami" in lowered:
            return self.reply(["I", "am", "in", self.cwd + "."], 0.01)
        if "whichservers" in lowered:
            return self.reply(self.which_servers().split(), 0.01)
        found = re.search(r"findtool (.+)", text)
        if found:
            return self.find_tool(found.group(1).strip())
        called = re.search(r"calltool (\S+) (\S+) (.+)", text)
        if called:
            return self.call_through(called.group(1), called.group(2), {"text": called.group(3).strip()})
        if lowered.strip() == "make a trial bot":
            def call(tool, arguments):
                tool_id = f"toolu_{uuid.uuid4().hex}"
                self.tool_use(tool_id, "mcp__agent-hub__" + tool, arguments)
                answer = self.call_tool(tool, arguments)
                self.tool_result(tool_id, answer)
                return answer

            return self.reply(make_trial_bot(call, "claude").split(), 0.01)
        asked = re.match(r"hubtool (\S+) (.+)", text, re.S)
        if asked:
            tool_id, arguments = f"toolu_{uuid.uuid4().hex}", json.loads(asked.group(2))
            self.tool_use(tool_id, "mcp__agent-hub__" + asked.group(1), arguments)
            answer = self.call_tool(asked.group(1), arguments)
            self.tool_result(tool_id, answer)
            return self.reply(("Hub: " + answer).split(), 0.01)
        if "whichsetup" in lowered:
            return self.reply(self.setup.split(), 0.01)
        if "serveit" in lowered:
            return self.reply(self.call_tool("process_start", WEB_SERVER).split(), 0.01)
        if "whoami" in lowered:
            return self.reply(f"I am {self.bot}.".split() if self.bot else ["I", "am", "nobody's", "bot."], 0.01)
        if text.startswith("Agent Hub restarted while you were working.") and self.resumed:
            if HELD_NOTE in text:
                return self.reply(self.held_answers(text).split(), 0.01)
            if "Reissue these unanswered requests" in text:
                if "AskUserQuestion:" in text and QUESTIONS[1]["question"] in text:
                    return self.questions()
                if "AskUserQuestion:" in text:
                    return self.replay("question", fresh_requests=True)
                if "Bash:" in text:
                    return self.replay("tool", fresh_requests=True)
            return self.reply(["Resumed", "session", self.id], 0.01)
        if text.startswith("Your last turn was cut short") and LIMIT_RESET in text:
            return self.reply(["Back", "at", "it."], 0.01)
        if reset and "count this notice" in text:
            return self.reply(f"Reset noted with: {text}".split(), 0.01)
        # A bot with nothing to say: it looks something up, then ends its turn without a reply.
        if "hush" in lowered:
            return self.reply(["NO_REPLY"], 0.01, work=("Let me check.", 1))
        if "mute" in lowered:
            return self.reply(["NO_REPLY"], 0.01, work=(0.1,))
        if "narrate" in lowered:
            last = 30 if "hold" in lowered else 1
            return self.reply(["The", "build", "passes."], 0.01, work=(1, 1, NARRATED[0], 1, NARRATED[1], 1, last))
        if "busy until stopped" in lowered:
            return self.reply(["Working."], None)
        if "busy" in lowered:
            return self.reply(["Done."], 0.01, work=(20, 4), multiline="multiline" in lowered)
        if "background job" in lowered:
            gate = re.search(r"background job until (\S+?)\.?(?:\s|$)", text)
            return self.background_job(gate and gate.group(1), "leaving a command" in lowered, "then check" in lowered)
        if "slow" in lowered:
            return self.reply(["Working", "on", "it,", "slowly:"] + [f"step {n}." for n in range(1, 40)], 0.4)
        if "questions" in lowered:
            return self.questions()
        self.brief_limit = "briefly" in lowered
        for word, name in TURNS.items():
            if word in lowered:
                return self.replay(name)
        return self.reply(("OK: " + text).split(), 0.01)

    def plan(self, text):
        """A ticket's planner (Agent Hub's message begins PLANNER, or answers a version): writes the next
        version of its ticket's Plan with task_plan, and says so."""
        ticket = re.search(r"\b(AH-\d+)\b", text)
        ticket = ticket.group(1) if ticket else "AH-?"
        if "nowrite" in text.lower():
            return self.reply(f"Read the code for {ticket}.".split(), 0.01)
        n = self.plans.get(ticket, 0) + 1
        self.plans[ticket] = n
        answer = self.call_tool("task_plan", {"id": ticket, "plan": plan_text(n, ticket)})
        return self.reply(f"Wrote plan v{n} of {ticket}. {answer}".split(), 0.01)

    def run(self):
        while True:
            line = self.read_line(3600)
            if line is None:
                continue
            if line.get("type") == "control_request":
                self.answer(line)
            elif line.get("type") == "user":
                if line.get("uuid"):
                    self.lifecycle(line, "queued")
                    self.queued.append(line)
                else:
                    self.turn(line)
            # What was sent during the turn and not taken in: a turn of its own.
            while self.queued and not self.pending:
                first = self.queued[0]
                texts = self.take_in()
                self.turn({**first, "message": {"role": "user", "content": "\n".join(texts)}})


class Transcript:
    """The conversation as Claude Code keeps it: a record a message, each naming the one before it."""

    def __init__(self, session, cwd, resumes_at):
        projects = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude") / "projects"
        folder = projects / re.sub(r"[^a-zA-Z0-9]", "-", cwd)
        # A session goes on in the folder it was started in.
        kept = list(projects.glob(f"*/{session}.jsonl"))
        self.path = kept[0] if kept else folder / f"{session}.jsonl"
        self.session, self.cwd = session, cwd
        records = self.records()
        self.last = resumes_at or (records[-1]["uuid"] if records else None)

    def records(self):
        if not self.path.exists():
            return []
        # The adapter adds some of its own, which are no messages.
        records = [json.loads(line) for line in self.path.read_text().splitlines()]
        return [record for record in records if "uuid" in record and "message" in record]

    def add(self, message):
        kept = {key: message[key] for key in ("type", "message", "uuid", "origin") if key in message}
        kept.setdefault("uuid", str(uuid.uuid4()))
        now = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
        record = {"parentUuid": self.last, "isSidechain": False, **kept, "timestamp": now, "userType": "external",
                  "cwd": self.cwd, "sessionId": self.session, "version": VERSION}
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path, "a", encoding="utf-8") as file:
            file.write(json.dumps(record) + "\n")
        self.last = kept["uuid"]

    def said(self):
        """The user's messages up to now, those of a branch left behind left out."""
        records = {record["uuid"]: record for record in self.records()}
        said, at = [], self.last
        while at in records:
            record = records[at]
            content = record["message"].get("content")
            if record["type"] == "user" and not (isinstance(content, list) and any(
                    block.get("type") == "tool_result" for block in content)):
                said.insert(0, text_of(record))
            at = record["parentUuid"]
        return said


def fill(line):
    """Has the requests `line` tells of take just over 150,000 tokens."""
    event = line.get("event", {})
    for holder in (line.get("message", {}), event.get("message", {}), event):
        if isinstance(holder, dict) and isinstance(holder.get("usage"), dict):
            holder["usage"].update(input_tokens=1, output_tokens=0, cache_creation_input_tokens=0,
                                   cache_read_input_tokens=150_000, iterations=[])


def what_is_asked(text):
    """A message as it's echoed, the part of it that asks for something (which picks the turn), and whether the
    app said first that a usage limit has reset."""
    notice = LIMIT_RESET + "\n"
    reset = text.startswith(notice)
    text = text.removeprefix(notice)
    # A bot's own last update, quoted in front of the message, isn't what it's asked.
    asked = re.sub(r"^The user hasn't answered your last update.*?\nYour last update[^\n]*\n+", "", text, flags=re.S)
    asked = re.sub(r"^You answered the user[^\n]*\n+", "", asked)
    # It's echoed without the instructions in between, which would fill the chat.
    text = re.sub(r"(hasn't answered your last update).*?\n(Your last update)", r"\1. \2", text, count=1, flags=re.S)
    # The note after an answer is echoed behind the message, so the message still reads first.
    text = re.sub(r"^(You answered the user)[^\n]*\n+(.*)", r"\2 [\1]", text, flags=re.S)
    if re.match(r"Pull request (?:PR-|r)\d+: (?:changes requested|comments)\n\n", text):
        # The review's feedback, without the app's instructions at the end.
        asked = text.rsplit("\n\n", 1)[0]
    return text, asked, reset


def quiet_review(asked):
    """The pull request of an operator's comment `Quiet review answer`, or `fallback`, and whether it's that one."""
    quiet = re.match(r"The operator commented on pull request (PR-\d+) \(.*?\): Quiet review (answer|fallback)", asked)
    if not quiet:
        return None
    assert "The user reads your answer on the pull request, not in this chat." in asked
    assert asked.endswith("End the turn with exactly NO_REPLY.")
    return quiet.group(1), quiet.group(2) == "fallback"


def merge_asked(text):
    """The merge an approved pull request's answer asks for: its branch, its base, the pull request and the ticket."""
    merge = re.search(r"Squash-merge (\S+) into (\S+) as one commit", text)
    review = re.search(r'pull_request_review with pull_request "([\w-]+)"', text)
    ticket = re.search(r'task_complete with id "([\w-]+)"', text)
    if merge and (review or ticket):
        return *merge.groups(), review and review.group(1), ticket and ticket.group(1)
    return None


def make_trial_bot(call, agent):
    """Makes a bot on `agent` and writes to it, with `call` for Agent Hub's tools; what to say of it."""
    # Agent Hub's own agent is a new bot's only when it's named.
    named = {"agent": agent} if agent == "hub" else {}
    answer = call("bot_create", {"name": "Trial", "instructions": "whoami", **named})
    try:
        made = json.loads(answer)
        assert made["id"] == "trial" and made["name"] == "Trial" and made["agent"] == agent
        assert (Path(made["home"]) / "instructions.md").read_text() == "whoami"
        thread = made["thread"]
    except (ValueError, KeyError, OSError, AssertionError):
        return f"Couldn't make Trial: {answer}"
    sent = call("thread_send", {"thread": thread, "message": "Check the green lamp.", "reply": False})
    return "Trial is ready." if sent == f"Sent to thread {thread}." else sent


def plan_text(version, ticket):
    return f"Plan v{version} of {ticket}\n\n1. Read the README\n2. Fix the typo in its first line"


def carried_on(text):
    """The reply to the handoff of a thread another agent started: who it takes over from,
    and the last thing that agent said, which stays as it is."""
    named = re.search(r"continuing work that (.+?) started", text)
    previous = named.group(1) if named else "another agent"
    said = re.findall(rf"^{re.escape(previous)}: (.+)$", text, re.M)
    return f"Carrying on after {previous}. Already done, not redone: {said[-1] if said else 'nothing yet'}"


def text_of(message):
    content = message.get("message", {}).get("content", "")
    if isinstance(content, list):
        return " ".join(block.get("text", "") for block in content if isinstance(block, dict))
    return str(content)


def name_chat(args):
    """The one-shot request that titles a chat, asked as the app does."""
    prompt = args[-1]
    flags = " ".join(args[:-1])
    for required in ("--model haiku", "--tools  ", "--strict-mcp-config", "--no-session-persistence"):
        if required not in flags:
            sys.exit(f"fake-claude.py: the title request lacks {required.strip()}: {args[:-1]}")
    print(title(prompt))


def title(prompt):
    """What the request `prompt` for a chat's title is answered with."""
    first = re.search(r"<first_message>\n(.*?)\n</first_message>", prompt, re.S)
    message = first.group(1) if first else ""
    # What was asked, for the checks: one line a request in $XDG_STATE_HOME/fake-title-requests.
    state = os.environ.get("XDG_STATE_HOME")
    if state:
        with open(os.path.join(state, "fake-title-requests"), "a") as asked:
            asked.write("asked: " + (message.strip().splitlines() or [""])[0] + "\n")
    if "failtitle" in message:
        sys.exit("no title today")
    if "autoname" in message:
        return "Chat about " + " ".join(message.split()[:3])
    # A title that is the first line, as a model might give a short message.
    return message.strip().splitlines()[0] if message.strip() else ""


def emit(line):
    print(json.dumps(line), flush=True)


def pi_models(args):
    """pi-claude-code asking for the account's models."""
    for line in sys.stdin:
        request = json.loads(line)
        if request.get("type") == "control_request":
            response = {**answers()["initialize"], "request_id": request["request_id"]}
            emit({"type": "control_response", "response": response})


def said(frame):
    content = frame["message"]["content"]
    if isinstance(content, str):
        return content
    return "".join(block.get("text", "") for block in content if block.get("type") == "text")


def reply_with(model, block, stop_reason, input_tokens=10):
    """One response as Claude Code streams it, then whole."""
    usage = {"input_tokens": input_tokens, "output_tokens": 5}
    message = {"id": "msg_" + uuid.uuid4().hex, "type": "message", "role": "assistant", "model": model,
               "content": [], "stop_reason": None, "usage": usage}
    empty, delta = block, None
    if block["type"] == "text":
        empty, delta = {"type": "text", "text": ""}, {"type": "text_delta", "text": block["text"]}
    else:
        empty = {**block, "input": {}}
        delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
    for event in [
        {"type": "message_start", "message": message},
        {"type": "content_block_start", "index": 0, "content_block": empty},
        {"type": "content_block_delta", "index": 0, "delta": delta},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": 5}},
        {"type": "message_stop"},
    ]:
        emit({"type": "stream_event", "event": event})
    emit({"type": "assistant", "message": {**message, "content": [block], "stop_reason": stop_reason}})


def pi_search(args):
    """The search of Agent Hub's own agent: the recorded one, changed by a word in the query."""
    asked = json.loads(sys.stdin.read())
    query = asked["query"]
    log = os.environ.get("FAKE_CLAUDE_LOG")
    if log:
        with open(log, "a", encoding="utf-8") as file:
            file.write(json.dumps({"pid": os.getpid(), "pgid": os.getpgrp(), "model": args[args.index("--model") + 1],
                                   "search": asked, "cwd": os.getcwd(), "args": args, "env": sorted(os.environ)}) + "\n")
    recorded = Path(__file__).resolve().parent.parent / "helper/tests/fixtures/search-claude.jsonl"
    for line in map(json.loads, recorded.read_text(encoding="utf-8").splitlines()):
        kind = line["type"]
        if kind == "system" and "api key" in query:
            line["apiKeySource"] = "ANTHROPIC_API_KEY"
        elif kind == "rate_limit_event":
            info = line["rate_limit_info"]
            info["resetsAt"] = info["unifiedWindows"]["five_hour"]["resetsAt"] = int(time.time()) + 3600
            if "paid" in query:
                info.update(isUsingOverage=True, overageStatus="allowed")
            elif "refused" in query:
                info["status"] = "rejected"
        elif kind == "user" and "nothing" in query:
            line["tool_use_result"]["results"] = []
        elif kind == "user" and ("refused" in query or "signed out" in query):
            return emit({"type": "result", "subtype": "success", "is_error": True,
                         "result": "Not logged in" if "signed out" in query else "You've hit your limit"})
        emit(line)
        if kind == "assistant" and "stuck" in query:
            time.sleep(600)


def to_planner(text):
    """Whether `text` is one of Agent Hub's messages to a ticket's planner."""
    return text.startswith(PLANNER) or any(words in text for words in PLANNER_AGAIN) and "task_plan" in text


def pi_turn(args):
    """One request of a turn of Agent Hub's own agent."""
    model = args[args.index("--model") + 1]
    log = os.environ.get("FAKE_CLAUDE_LOG")
    if log:
        with open(log, "a", encoding="utf-8") as file:
            file.write(json.dumps({"pid": os.getpid(), "pgid": os.getpgrp(), "model": model, "env": {
                name: value for name, value in os.environ.items() if name.startswith("PI_CLAUDE_CODE")}}) + "\n")
    asked = []
    for line in sys.stdin:
        frame = json.loads(line)
        if frame["type"] == "user":
            asked.append(frame)
        # History, replayed: a user message is acknowledged, a reply only taken in.
        if frame.get("shouldQuery") is False:
            emit({"type": "result", "subtype": "success", "num_turns": 0, "is_error": False})
        elif frame["type"] == "user":
            break
    else:
        return
    content = asked[-1]["message"]["content"]
    results = [block for block in content if not isinstance(content, str) and block.get("type") == "tool_result"]
    message = said(asked[-1])
    resets = int(time.time()) + 3600
    window = {"utilization": 0.4, "resetsAt": resets, "status": "allowed"}
    limit = {"status": "allowed", "resetsAt": resets, "rateLimitType": "five_hour", "isUsingOverage": False,
             "unifiedWindows": {"five_hour": window, "seven_day": {**window, "utilization": 0.2}}}
    refused = None
    if "hit the limit" in message:
        # The recorded refusal (limit.jsonl), resetting in an hour.
        recorded = load("limit")
        limit = next(line["rate_limit_info"] for line in recorded if line["type"] == "rate_limit_event")
        limit["resetsAt"] = limit["unifiedWindows"]["five_hour"]["resetsAt"] = resets
        refused = next(said(line) for line in recorded if line["type"] == "assistant")
    elif "credits" in message:
        limit.update(isUsingOverage=True, overageStatus="allowed")
    elif "third party" in message:
        refused = ("API Error: 400 Third-party apps now draw from your extra usage, not your plan limits. "
                   "Add more at claude.ai/settings/usage and keep going.")
    emit({"type": "system", "subtype": "init", "model": model})
    emit({"type": "rate_limit_event", "rate_limit_info": limit})
    if refused:
        emit({"type": "assistant", "error": "rate_limit", "message": {
            "role": "assistant", "model": "<synthetic>", "content": [{"type": "text", "text": refused}]}})
        emit({"type": "result", "subtype": "success", "is_error": True, "result": refused})
        return
    command = re.search(r"run `(.+)`", message)
    search = re.match(r"search (.+)", message)
    if "slow" in message:
        time.sleep(600)
    if to_planner(message) and not results:
        # A version for each such message of the conversation given, so a lost one shows.
        ticket = re.search(r"\bAH-\d+\b", message)
        ticket = ticket.group() if ticket else "AH-?"
        version = sum(to_planner(said(frame)) for frame in asked)
        call = {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex, "name": "mcp__pi__mcp__agent-hub__task_plan",
                "input": {"id": ticket, "plan": f"Plan v{version} of {ticket}\n\n1. Read the README"}}
        reply_with(model, call, "tool_use")
        emit({"type": "result", "subtype": "error_max_turns", "is_error": True})
        return
    if command and not results:
        call = {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex, "name": "mcp__pi__bash",
                "input": {"command": command.group(1)}}
        # `heavy` in the message: the context reported with the call is 100,000 tokens.
        reply_with(model, call, "tool_use", 100_000 if "heavy" in message else 10)
        emit({"type": "result", "subtype": "error_max_turns", "is_error": True})
        return
    if search and not results:
        call = {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex, "name": "mcp__pi__search_web",
                "input": {"query": search.group(1)}}
        reply_with(model, call, "tool_use")
        emit({"type": "result", "subtype": "error_max_turns", "is_error": True})
        return
    if results:
        output = results[-1]["content"]
        text = output if isinstance(output, str) else said({"message": {"content": output}})
        reply = f"Done: {text.strip()}"
    else:
        reply = f"Claude: {message} (after {len(asked) - 1} messages)"
    reply_with(model, {"type": "text", "text": reply}, "end_turn")
    emit({"type": "result", "subtype": "success", "is_error": False})


def auth(args):
    folder = os.environ.get("FAKE_CLAUDE_ACCOUNT")
    signed_in = Path(folder, "signed-in") if folder else None
    if args[:1] == ["status"]:
        if signed_in and not signed_in.exists():
            print(json.dumps({"loggedIn": False, "authMethod": "none"}))
            sys.exit(1)
        plan = os.environ.get("FAKE_CLAUDE_PLAN")
        print(json.dumps({"loggedIn": True, "authMethod": "claude.ai",
                          **({"email": "claude.person@example.com"} if signed_in else {}),
                          **({"subscriptionType": plan} if plan else {})}))
    elif args[:2] == ["login", "--claudeai"] and signed_in:
        print("Opening browser to sign in\u2026\nIf the browser didn't open, visit:\n"
              "https://claude.example/oauth/authorize?state=private-state", flush=True)
        if browser := os.environ.get("BROWSER"):
            # As Claude Code does: another address, which comes back to it by itself.
            subprocess.run([browser, "https://claude.example/oauth/authorize?callback=localhost&state=private-state"],
                           check=False)
        print("Paste code here if prompted > ", end="", flush=True)
        if Path(folder, "browser-stays").exists():
            if sys.stdin.readline().strip() != "good-code":
                sys.exit(1)
        else:
            time.sleep(1)
        signed_in.touch()
        print("\nLogin successful.")
    elif args[:1] == ["logout"] and signed_in:
        signed_in.unlink(missing_ok=True)
        print("Successfully logged out from your Anthropic account.")
    else:
        sys.exit(1)


def main():
    # The SDK gives a flag its value with `=`.
    args = [part for arg in sys.argv[1:] for part in (arg.split("=", 1) if re.match(r"--[\w-]+=", arg) else [arg])]
    if "-p" in args and "--input-format" not in args and "<first_message>" in args[-1]:
        name_chat(args)
    elif "--version" in args or "-v" in args:
        print(f"{VERSION} (Claude Code)")
    elif args[:1] == ["auth"]:
        auth(args[1:])
    elif args[:1] == ["mcp"]:
        print("No MCP servers configured.")
    elif "--tools" in args and args[args.index("--tools") + 1] == "WebSearch":
        pi_search(args)
    elif "--strict-mcp-config" in args and "dontAsk" in args:
        (pi_turn if "--system-prompt-file" in args else pi_models)(args)
    else:
        Session(args).run()


if __name__ == "__main__":
    main()
