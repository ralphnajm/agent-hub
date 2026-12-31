#!/usr/bin/env python3
"""A stand-in `codex` CLI for the headless UI checks (scripts/check-ui.sh) and
the app's tests, answering the app the way Codex's app server does, in the
shape of the sessions recorded under crates/ar-codex/tests/fixtures/<version>/.
It never reaches a model.

    fake-codex.py --version         the recorded version
    fake-codex.py login status      signed in, unless $XDG_STATE_HOME/fake-codex-signed-out is there
    fake-codex.py app-server        a JSON-RPC session on stdin and stdout
    fake-codex.py exec ... PROMPT   the one-shot request that names a chat, which answers the message's first
                                    line, or with `autoname` in it "Chat about <its
                                    first three words>"; with `failtitle` it fails. It has to be
                                    asked as the app does: nothing saved, no MCP servers.

In a session it answers `initialize`, `model/list` (the recorded models),
`thread/start` and `thread/resume` (in the folder asked for), `skills/list`, `account/rateLimits/read`,
`account/rateLimitResetCredit/consume` and `turn/interrupt`, and what the app's agent-hub-acp asks besides: a
thread's turns and items, `thread/name/set`, `thread/revert`, which takes turns back, and the title it wants of a
thread without one (`fake-codex-titles` is there from then on). Threads
are kept in `$XDG_STATE_HOME/fake-codex-threads.json` (else in `$CODEX_HOME`), and one process has a thread at a
time, as with Codex: another that resumes it is refused. Each `turn/start` plays a turn picked by a word in its message:

    whichservers    the reply "Servers: <names>; off: <names>." with the MCP servers of
                    the thread's settings (`config.mcp_servers`): those on, then those
                    turned off, as Codex's own are; then for each with environment
                    variables or headers "<server>: <NAME>=<value>, …", the values as
                    its process has them; given Agent Hub's gateway, "Behind the
                    gateway: <names>." too
    whichsetup      the reply "Model: <model>; prompt: its own.", "default" without a model
                    asked for, and "more" for its prompt when the app added to it
                    (`developerInstructions`)
    findtool <query>   searches the user's MCP servers through Agent Hub's gateway
                    (`tool_search`, started as the thread's settings say): the reply
                    "Found: <server>.<tool>, …. <server> says: <its instructions>"
    calltool <server> <tool> <text>   calls that tool with `{"text": <text>}` through
                    the gateway (`tool_call`), asking first as Codex does, with an
                    elicitation about the gateway's own tool: the reply "Called: <answer>"
    hubtool <tool> <arguments>   calls that tool of Agent Hub's own server, started as the
                    thread's settings say, with the arguments (JSON, whatever follows it): the reply "Hub: <answer>"; with
                    "slowly" before it, it goes on for some 8 s after the call
    limit          the turn fails at the plan's usage limit (`usageLimitExceeded`),
                    after an `account/rateLimits/updated` saying the 5-hour window
                    is used up for an hour; `account/rateLimits/read` says the same
                    from then on, in every session, until that hour is over
    workspace credits   the same 5-hour limit, with a workspace credit error
                    whose windows are only available from `account/rateLimits/read`;
                    with "briefly", the window resets in 20 seconds
    editfile <name> writes the file <name> in the thread's folder and says so as the recorded
                    file change does (edit.jsonl), then "Added zirconium to <name>."
    permission      asks whether a command may run, as recorded (approval.jsonl): then "DONE", or once it's refused
                    the turn ends there, as Codex's do
    whatwassaid     the reply "You said: <message> / <message>.", the user's messages before it in the thread as it
                    stands, without those taken back
    whereami        the reply "I am in <folder>.", the thread's folder
    slow            a reply streamed a word every 0.4 s, for Stop
    anything else   the reply "OK: <the message>"

Agent Hub's handoff of a thread another agent started (a thread continued
with Codex) gets the reply "Carrying on after <that agent>. Already done, not
redone: <what that agent said last>", whatever words it holds.

Limit resets: with `$XDG_STATE_HOME/fake-codex-resets.json` (a list of
{"id", "title", "expiresAt"}), `account/rateLimits/read` lists them as the
account's reset credits, and consuming one takes it off the list and lifts the
limit (`nothingToReset` without a limit, `noCredit` for one not listed,
`alreadyRedeemed` for an idempotency key seen before).

Usage: with `$XDG_STATE_HOME/fake-codex-used` (a number), both windows read as
that share used, unless a limit holds. `FAKE_CODEX_EMPTY_MODELS=1` makes the
model list empty.
"""

import fcntl
import json
import os
from pathlib import Path
import re
import select
import subprocess
import sys
import time
import uuid

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VERSION = os.environ.get("AR_FAKE_CODEX_VERSION", "0.172.0")
FIXTURES = os.environ.get("AR_FAKE_CODEX_FIXTURES", os.path.join(ROOT, "crates/ar-codex/tests/fixtures", VERSION))
# How Agent Hub's handoff to the agent that carries a thread on begins (ar_agents::handoff::CONTINUATION).
CONTINUATION = "Agent Hub: you're continuing work that"
DEFAULT_MODEL = "gpt-6.2-sol"


def recorded(name, request_id):
    """The recorded answer to the request `request_id` of the session `name`."""
    with open(os.path.join(FIXTURES, f"{name}.jsonl"), encoding="utf-8") as lines:
        for line in lines:
            line = json.loads(line) if line.strip() else {}
            if line.get("id") == request_id and "result" in line:
                return line["result"]
    return {}


def recorded_change(status):
    """The first file change of the recorded edit (edit.jsonl), as it started or completed."""
    method = "item/started" if status == "inProgress" else "item/completed"
    with open(os.path.join(FIXTURES, "edit.jsonl"), encoding="utf-8") as lines:
        for line in lines:
            line = json.loads(line) if line.strip() else {}
            item = (line.get("params") or {}).get("item") or {}
            if line.get("method") == method and item.get("type") == "fileChange":
                return item
    sys.exit("fake-codex.py: edit.jsonl has no file change")


def carried_on(text):
    """The reply to the handoff of a thread another agent started: who it takes over from,
    and the last thing that agent said, which stays as it is."""
    named = re.search(r"continuing work that (.+?) started", text)
    previous = named.group(1) if named else "another agent"
    said = re.findall(rf"^{re.escape(previous)}: (.+)$", text, re.M)
    return f"Carrying on after {previous}. Already done, not redone: {said[-1] if said else 'nothing yet'}"


def which_servers(servers):
    """The thread's MCP servers and their values, as the process has them."""
    def held(variable):
        return os.environ.get(variable, "<unset>")

    on = sorted(name for name, server in servers.items() if server.get("enabled", True))
    off = sorted(name for name, server in servers.items() if not server.get("enabled", True))
    said = "Servers: " + ", ".join(on) + "; off: " + (", ".join(off) or "none") + "."
    gateway = servers.get("gateway", {}).get("args", [])
    if "--mcp-gateway" in gateway:
        behind = json.loads(gateway[gateway.index("--mcp-gateway") + 1])["servers"]
        said += " Behind the gateway: " + ", ".join(server["name"] for server in behind) + "."
    for name in on:
        server = servers[name]
        given = {**server.get("env", {}), **server.get("http_headers", {})}
        values = dict(server.get("env_http_headers", {}))
        # A program's variables are set by the app's launcher: `--mcp-env NAME=VARIABLE … -- command`.
        args = server.get("args", [])
        if "--mcp-env" in args and "--" in args:
            for pair in args[args.index("--mcp-env") + 1:args.index("--")]:
                key, _, variable = pair.partition("=")
                values[key] = variable
        shown = {**given, **{key: held(variable) for key, variable in values.items()}}
        shown.pop("AGENT_HUB_APP_SOCKET", None)  # where the app is, not a value to show
        if shown:
            said += f" {name}: " + ", ".join(f"{key}={value}" for key, value in sorted(shown.items())) + "."
    return said


class Server:
    def __init__(self):
        state = os.environ.get("XDG_STATE_HOME")
        # Until when the plan's limit holds, and where each thread works, across sessions.
        self.limit_file = Path(state) / "fake-codex-limit" if state else None
        kept = state or os.environ.get("CODEX_HOME")
        self.threads_file = Path(kept) / "fake-codex-threads.json" if kept else None
        self.kept = {}
        self.lock = None
        # Whether the turn has its own message, and those it took in since.
        self.replying, self.joined = False, []
        # The threads agent-hub-acp has a title made in.
        self.titles = {}
        # Whether the last tool call's answer was an error.
        self.refused = False
        # What the plan's limit was reached for, when that's credits (also for the reads after it).
        self.credits_file = self.limit_file and self.limit_file.with_name("fake-codex-credits")
        self.resets_file = Path(state) / "fake-codex-resets.json" if state else None
        self.redeemed_file = Path(state) / "fake-codex-redeemed.json" if state else None
        self.used_file = Path(state) / "fake-codex-used" if state else None
        self.buffer = b""
        self.thread = None
        self.model = DEFAULT_MODEL
        # The MCP servers of the thread's settings.
        self.servers = {}

    def emit(self, line):
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", **line}) + "\n")
        sys.stdout.flush()

    def notify(self, method, params):
        self.emit({"method": method, "params": params})

    def read_line(self, timeout):
        """The next line from the app, or None after `timeout` seconds; EOF ends the server."""
        deadline = time.time() + timeout
        while b"\n" not in self.buffer:
            left = deadline - time.time()
            if left <= 0:
                return None
            ready, _, _ = select.select([sys.stdin], [], [], left)
            if not ready:
                return None
            chunk = os.read(sys.stdin.fileno(), 65536)
            if not chunk:
                sys.exit(0)
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line) if line.strip() else self.read_line(timeout)

    def limited_until(self):
        """When the plan's limit resets, while one holds."""
        if self.limit_file and self.limit_file.exists():
            reset = int(self.limit_file.read_text())
            if reset > time.time():
                return reset
        return None

    @property
    def reached(self):
        depleted = self.credits_file is not None and self.credits_file.exists()
        return "workspace_member_credits_depleted" if depleted else None

    def rate_limits(self):
        reset = self.limited_until()
        now = int(time.time())
        used = float(self.used_file.read_text()) if self.used_file and self.used_file.exists() else None
        return {
            "limitId": "codex", "limitName": None,
            "primary": {"usedPercent": 100 if reset else used if used is not None else 12, "windowDurationMins": 300,
                        "resetsAt": reset or now + 3 * 3600},
            "secondary": {"usedPercent": used if used is not None else 26, "windowDurationMins": 10080, "resetsAt": now + 3 * 86400},
            "credits": {"hasCredits": False, "unlimited": False, "balance": None},
            "planType": "team", "rateLimitReachedType": self.reached if reset else None,
        }

    def resets(self):
        """The reset credits the account has, if it has any."""
        if self.resets_file and self.resets_file.exists():
            return json.loads(self.resets_file.read_text())
        return None

    def reset_summary(self):
        resets = self.resets()
        if resets is None:
            return None
        credits = [{"id": reset["id"], "resetType": "codexRateLimits", "status": "available",
                    "grantedAt": int(time.time()) - 86400, "expiresAt": reset.get("expiresAt"),
                    "title": reset.get("title"), "description": None} for reset in resets]
        return {"availableCount": len(credits), "credits": credits}

    def consume(self, params):
        redeemed = json.loads(self.redeemed_file.read_text()) if self.redeemed_file.exists() else []
        if params.get("idempotencyKey") in redeemed:
            return "alreadyRedeemed"
        resets = self.resets() or []
        wanted = params.get("creditId") or (resets[0]["id"] if resets else None)
        if not any(reset["id"] == wanted for reset in resets):
            return "noCredit"
        if self.limited_until() is None:
            return "nothingToReset"
        self.resets_file.write_text(json.dumps([reset for reset in resets if reset["id"] != wanted]))
        self.redeemed_file.write_text(json.dumps([*redeemed, params.get("idempotencyKey")]))
        self.limit_file.unlink()
        return "reset"

    def threads(self, change=None):
        """The threads kept, by id; `change` changes them."""
        if self.threads_file is None:
            if change:
                change(self.kept)
            return self.kept
        self.threads_file.parent.mkdir(parents=True, exist_ok=True)
        with open(self.threads_file, "a+", encoding="utf-8") as file:
            fcntl.flock(file, fcntl.LOCK_EX)
            file.seek(0)
            threads = json.loads(file.read() or "{}")
            if change:
                change(threads)
                file.truncate(0)
                file.write(json.dumps(threads))
        return threads

    def keep(self, item):
        """Adds `item` to the running turn, as it's kept."""
        now = int(time.time() * 1000)
        item = {**item, "startedAtMs": now, "completedAtMs": now}
        self.threads(lambda threads: threads[self.thread]["turns"][-1]["items"].append(item))
        return item

    def turns(self):
        return self.threads()[self.thread]["turns"]

    def has_lock(self, thread):
        """Whether this process has `thread` now, for as long as it runs."""
        if self.threads_file is None:
            return True
        self.lock = open(self.threads_file.with_name(f"fake-codex-{thread}.lock"), "w")
        try:
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return False
        return True

    def thread_said(self, thread, folder):
        now = int(time.time())
        return {"id": thread, "sessionId": thread, "environments": [{"environmentId": "local", "cwd": folder}],
                "name": self.threads().get(thread, {}).get("name"),
                "preview": "", "ephemeral": False, "historyMode": "paginated", "modelProvider": "openai",
                "model": self.model, "reasoningEffort": "medium", "createdAt": now, "updatedAt": now,
                "status": {"type": "idle"}, "path": f"/sessions/{thread}.jsonl", "cwd": folder, "cliVersion": VERSION, "turns": []}

    def settings_said(self, folder):
        mode = self.mode or {}
        return {"model": self.model, "modelProvider": "openai", "serviceTier": None, "cwd": folder,
                "runtimeWorkspaceRoots": [folder], "instructionSources": [], "approvalPolicy": "on-request",
                "approvalsReviewer": mode.get("approvalsReviewer") or "user",
                "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": False},
                "activePermissionProfile": {"id": mode.get("permissions") or ":workspace", "extends": None},
                "reasoningEffort": "medium", "multiAgentMode": "explicitRequestOnly"}

    def open_thread(self, params):
        """Starts a thread in the folder asked for, or resumes one."""
        folder = params.get("cwd") or os.getcwd()
        if params.get("ephemeral"):
            thread = str(uuid.uuid4())
            self.titles[thread] = folder
            return {"thread": {**self.thread_said(thread, folder), "ephemeral": True, "path": None}, **self.settings_said(folder)}
        self.thread = params.get("threadId") or str(uuid.uuid4())
        known = self.threads().get(self.thread)
        # One the checks made up, or from before the stand-in kept turns.
        folder = params.get("cwd") or (known or {}).get("folder") or folder
        if not self.has_lock(self.thread):
            thread, self.thread = self.thread, None
            raise ValueError(f"thread {thread} already has an active writer")
        self.threads(lambda threads: threads.setdefault(self.thread, {"folder": folder, "turns": []}))
        self.folder = folder
        self.model = params.get("model") or DEFAULT_MODEL
        self.asked_model = params.get("model")
        self.mode = params
        self.servers = (params.get("config") or {}).get("mcp_servers", {})
        self.prompt = "more" if params.get("developerInstructions") else "its own"
        # Where its history ends, which has agent-hub-acp read it.
        ends = {"itemsBackwardsCursor": "end", "turnsBackwardsCursor": "end"} if params.get("threadId") else {}
        return {"thread": self.thread_said(self.thread, folder), **self.settings_said(folder), **ends}

    @property
    def setup(self):
        return f"Model: {self.asked_model or 'default'}; prompt: {self.prompt}."

    def title(self, request):
        """A title for the thread, asked in one of its own: noted, since the app has none made for a new thread."""
        if self.threads_file:
            self.threads_file.with_name("fake-codex-titles").touch()
        thread, turn = request["params"]["threadId"], str(uuid.uuid4())
        self.emit({"id": request["id"], "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        self.notify("turn/started", {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}})
        item = {"type": "agentMessage", "id": "msg_" + uuid.uuid4().hex, "text": json.dumps({"title": "A title"})}
        self.notify("item/completed", {"threadId": thread, "turnId": turn, "item": item})
        self.notify("turn/completed", {"threadId": thread, "turn": {
            "id": turn, "status": "completed", "items": [item], "itemsView": "summary", "error": None}})

    def took_in(self, turn, params):
        """The turn takes in the message of `params`."""
        if self.replying:
            self.joined.append(" ".join(part.get("text", "") for part in params.get("input", [])))
        item = self.keep({"type": "userMessage", "id": str(uuid.uuid4()),
                          "clientId": params.get("clientUserMessageId"), "content": params.get("input", [])})
        for method in ("item/started", "item/completed"):
            self.notify(method, {"threadId": self.thread, "turnId": turn, "item": item})

    def history(self, method, params):
        """A page, the only one, of the thread's turns or of the items in them."""
        turns = self.turns()
        if method == "thread/turns/list":
            data = [{**turn, "itemsView": "summary", "error": None} for turn in turns]
        else:
            data = [{"turnId": turn["id"], "item": item} for turn in turns for item in turn["items"]
                    if params.get("turnId") in (None, turn["id"])]
        if params.get("sortDirection") == "desc":
            data.reverse()
        return {"data": data[:params.get("limit") or len(data)], "nextCursor": None, "backwardsCursor": None}

    def revert(self, params):
        """Takes back the turn `beforeTurnId` and those after it."""
        def cut(threads):
            turns = threads[self.thread]["turns"]
            at = next(at for at, turn in enumerate(turns) if turn["id"] == params["beforeTurnId"])
            del turns[at:]

        self.threads(cut)
        self.notify("thread/reverted", {"threadId": self.thread})
        return {"thread": self.thread_said(self.thread, self.folder)}

    def answer(self, request):
        """Answers a request that isn't a turn; True if it interrupts the turn."""
        method, params = request.get("method"), request.get("params") or {}
        if "id" not in request:
            return False
        if method == "model/list":
            result = {"data": []} if os.environ.get("FAKE_CODEX_EMPTY_MODELS") == "1" else recorded("reply", 2)
            for model in result["data"]:
                # What newer versions say besides.
                model.setdefault("inputModalities", ["text", "image"])
        elif method in ("thread/start", "thread/resume"):
            try:
                result = self.open_thread(params)
            except ValueError as refused:
                self.emit({"id": request["id"], "error": {"code": -32600, "message": str(refused)}})
                return False
        elif method == "thread/read":
            known = self.threads().get(params["threadId"], {})
            said = self.thread_said(params["threadId"], known.get("folder") or os.getcwd())
            loaded = params["threadId"] == self.thread
            result = {"thread": {**said, "status": {"type": "idle" if loaded else "notLoaded"}}}
        elif method in ("thread/turns/list", "thread/items/list"):
            result = self.history(method, params)
        elif method == "thread/revert":
            result = self.revert(params)
        elif method == "thread/goal/get":
            result = {"goal": None}
        elif method == "turn/start" and params.get("threadId") in self.titles:
            self.title(request)
            return False
        elif method == "thread/name/set":
            self.threads(lambda threads: threads[params["threadId"]].update(name=params["name"]))
            result = {}
        elif method == "turn/steer":
            self.emit({"id": request["id"], "result": {"turnId": self.running}})
            self.took_in(self.running, params)
            return False
        elif method == "initialize":
            result = {"userAgent": f"codex/{VERSION}", "codexHome": os.environ.get("CODEX_HOME", "/nowhere"),
                      "platformFamily": "unix", "platformOs": "linux"}
        elif method == "account/read":
            signed_out = os.path.exists(os.path.join(os.environ.get("XDG_STATE_HOME", ""), "fake-codex-signed-out"))
            account = None if signed_out else {"type": "chatgpt", "email": "demo@example.com", "planType": "team"}
            result = {"account": account, "requiresOpenaiAuth": True}
        elif method in ("experimentalFeature/list", "thread/backgroundTerminals/list"):
            result = {"data": [], "nextCursor": None}
        elif method == "permissionProfile/list":
            names = (":read-only", ":workspace", ":danger-full-access")
            result = {"data": [{"id": name, "description": None, "allowed": True} for name in names]}
        elif method == "config/read":
            result = {"config": {"model": None}, "layers": [], "origins": {}}
        elif method == "configRequirements/read":
            result = {"requirements": None}
        elif method == "skills/list":
            result = {"data": []}
        elif method == "account/rateLimits/read":
            limits = self.rate_limits()
            result = {"ordinaryUsageAllowed": self.limited_until() is None, "rateLimits": limits,
                      "rateLimitsByLimitId": {"codex": limits}, "accountId": "fake-account",
                      "rateLimitResetCredits": self.reset_summary()}
        elif method == "account/rateLimitResetCredit/consume":
            result = {"outcome": self.consume(params)}
        else:
            result = {}
        self.emit({"id": request["id"], "result": result})
        return method == "turn/interrupt"

    def through_gateway(self, tool, arguments, name="gateway"):
        """Calls `tool` of Agent Hub's gateway (the user's MCP servers are behind it), or of its
        server `name`, started as the thread's settings say; its answer's text."""
        server = self.servers.get(name)
        if server is None:
            return f"Agent Hub gave no {name}."
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}},
        ]
        done = subprocess.run([server["command"], *server["args"]], capture_output=True, text=True, timeout=60,
                              input="".join(json.dumps(request) + "\n" for request in requests))
        for line in done.stdout.splitlines():
            answer = json.loads(line) if line.strip() else {}
            if answer.get("id") == 2:
                self.refused = answer.get("result", {}).get("isError", False)
                return "".join(part.get("text", "") for part in answer.get("result", {}).get("content", []))
        return done.stderr.strip() or "No answer."

    def tool_item(self, item, tool, arguments, answer=None, server="gateway"):
        """An MCP tool call of the gateway's (or of `server`), started or (with its `answer`) completed."""
        return {"threadId": self.thread, "turnId": self.running,
                "item": {"type": "mcpToolCall", "id": item, "server": server, "tool": tool, "arguments": arguments,
                         "status": "inProgress" if answer is None else "failed" if self.refused else "completed",
                         "error": None,
                         "result": answer and {"content": [{"type": "text", "text": answer}]}}}

    def find_tool(self, query):
        """Searches the user's MCP servers through the gateway; says what was found."""
        item, arguments = "call_" + uuid.uuid4().hex, {"query": query}
        self.notify("item/started", self.tool_item(item, "tool_search", arguments))
        answer = self.through_gateway("tool_search", arguments)
        self.notify("item/completed", self.tool_item(item, "tool_search", arguments, answer))
        try:
            found = json.loads(answer)
        except ValueError:
            return answer
        names = [f"{server['server']}.{tool['tool']}" for server in found.get("servers", []) for tool in server["tools"]]
        said = "Found: " + (", ".join(names) or "nothing") + "."
        for server in found.get("servers", []):
            if server.get("instructions"):
                said += f" {server['server']} says: {server['instructions']}"
        return said

    def call_through(self, server, tool, arguments):
        """Calls a tool of one of the user's MCP servers through the gateway, asking first as
        Codex does: about the gateway's own tool."""
        item, given = "call_" + uuid.uuid4().hex, {"server": server, "tool": tool, "arguments": arguments}
        self.notify("item/started", self.tool_item(item, "tool_call", given))
        asked = "ask_" + uuid.uuid4().hex
        self.emit({"id": asked, "method": "mcpServer/elicitation/request", "params": {
            "threadId": self.thread, "turnId": self.running, "serverName": "gateway", "mode": "form",
            "requestedSchema": {"type": "object", "properties": {}},
            "message": "Allow the gateway MCP server to run tool \"tool_call\"?",
            "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "tool_call", "tool_params": given}}})
        while True:
            line = self.read_line(3600)
            if line is None:
                continue
            if line.get("id") == asked and "method" not in line:
                break
            self.answer(line)
        if (line.get("result") or {}).get("action") != "accept":
            self.notify("item/completed", self.tool_item(item, "tool_call", given, "The user declined."))
            return "Understood, I won't run it."
        answer = self.through_gateway("tool_call", given)
        self.notify("item/completed", self.tool_item(item, "tool_call", given, answer))
        return "Called: " + answer

    def hub_tool(self, tool, arguments):
        """Calls `tool` of Agent Hub's own server; its answer."""
        item = "call_" + uuid.uuid4().hex
        self.notify("item/started", self.tool_item(item, tool, arguments, server="agent-hub"))
        answer = self.through_gateway(tool, arguments, "agent-hub")
        self.notify("item/completed", self.tool_item(item, tool, arguments, answer, server="agent-hub"))
        return answer

    def interrupted(self, pause):
        """Waits `pause` seconds, answering what the app sends meanwhile; True if it asked to stop."""
        deadline = time.time() + pause
        while True:
            line = self.read_line(max(0, deadline - time.time()))
            if line is None:
                return False
            if self.answer(line):
                return True

    def may_run(self, turn):
        """Asks whether the recorded command may run, and says how it went; whether it did."""
        with open(os.path.join(FIXTURES, "approval.jsonl"), encoding="utf-8") as lines:
            lines = [json.loads(line) for line in lines if line.strip()]
        about, item = {"threadId": self.thread, "turnId": turn}, "exec-" + str(uuid.uuid4())
        asks = next(line for line in lines if line.get("method") == "item/commandExecution/requestApproval")
        items = [line["params"]["item"] for line in lines if (line.get("params") or {}).get("item", {}).get("type")
                 == "commandExecution"]
        # What newer versions say besides.
        actions = [{"type": "unknown", "command": items[0]["command"]}]
        more = {"id": item, "cwd": self.folder, "source": "agent", "commandActions": actions, "processId": None}
        command = {**items[0], **more}
        self.notify("item/started", {**about, "item": command})
        asked = "ask_" + uuid.uuid4().hex
        self.emit({"id": asked, "method": asks["method"], "params": {
            **asks["params"], **about, "itemId": item, "cwd": self.folder, "startedAtMs": int(time.time() * 1000)}})
        while True:
            line = self.read_line(3600)
            if line is None:
                continue
            if line.get("id") == asked and "method" not in line:
                break
            self.answer(line)
        ran = str((line.get("result") or {}).get("decision", "")).startswith("accept")
        done = {**items[-1], **more, "status": "completed" if ran else "declined",
                "exitCode": 0 if ran else None}
        self.notify("item/completed", {**about, "item": done})
        return ran

    def edit_file(self, name):
        """Writes `name` in the thread's folder, as a file change."""
        path = os.path.join(self.folder, name)
        Path(path).write_text("hello\n")
        item = "exec-" + str(uuid.uuid4())
        for status in ("inProgress", "completed"):
            change = recorded_change(status)
            changes = [{**change["changes"][0], "path": path}]
            method = "item/started" if status == "inProgress" else "item/completed"
            self.notify(method, {"threadId": self.thread, "turnId": self.running,
                                 "item": {**change, "id": item, "changes": changes}})

    def turn(self, request):
        text = "\n".join(item.get("text", "") for item in request["params"].get("input", [])
                         if item.get("type") == "text")
        lowered = text.lower()
        params, turn = request["params"], str(uuid.uuid4())
        self.running = turn
        self.model = params.get("model") or self.model
        self.asked_model = params.get("model") or self.asked_model
        now = int(time.time())
        kept = {"id": turn, "status": "completed", "items": [], "startedAt": now, "completedAt": now}
        self.threads(lambda threads: threads[self.thread]["turns"].append(kept))
        started = {"id": turn, "status": "inProgress", "items": [], "itemsView": "notLoaded", "error": None}
        self.emit({"id": request["id"], "result": {"turn": started}})
        self.notify("thread/status/changed", {"threadId": self.thread, "status": {"type": "active", "activeFlags": []}})
        self.notify("turn/started", {"threadId": self.thread, "turn": started})
        self.replying, self.joined = False, []
        self.took_in(turn, params)
        self.replying = True

        def completed(status, error=None):
            self.notify("thread/status/changed", {"threadId": self.thread, "status": {"type": "idle"}})
            self.notify("turn/completed", {"threadId": self.thread, "turn": {**started, "status": status, "error": error}})

        if text.startswith(CONTINUATION):
            words, pause = carried_on(text).split(), 0.01
        elif "Your usage limit has reset." in text:
            words, pause = ["Back", "at", "it."], 0.01
        elif "workspace credits" in lowered:
            if self.limit_file:
                seconds = 20 if "briefly" in lowered else 3600
                self.credits_file.touch()
                self.limit_file.write_text(str(int(time.time()) + seconds))
            # The refusal has no windows. They are only available through account/rateLimits/read.
            return completed("failed", {
                "message": "Your workspace is out of credits. Ask your workspace owner to refill in order to continue.",
                "codexErrorInfo": "usageLimitExceeded", "additionalDetails": None})
        elif text.startswith("Your questions were ") or text.startswith("Your background command "):
            # What Agent Hub says for the user, whatever words it holds.
            words, pause = ("OK: " + text).split(), 0.01
        elif re.search(r"hubtool (\S+) (.+)", text, re.S):
            tool, given = re.search(r"hubtool (\S+) (.+)", text, re.S).groups()
            words, pause = ("Hub: " + self.hub_tool(tool, json.JSONDecoder().raw_decode(given)[0])).split(), 0.01
            if "slowly" in lowered:
                words, pause = words[:2] + [f"step {n}." for n in range(1, 21)], 0.4
        elif "limit" in lowered:
            if self.limit_file and self.limited_until() is None:
                self.limit_file.write_text(str(int(time.time()) + 3600))
            self.notify("account/rateLimits/updated", {"rateLimits": self.rate_limits()})
            return completed("failed", {
                "message": "You've hit your usage limit. Try again when it resets.",
                "codexErrorInfo": "usageLimitExceeded", "additionalDetails": None})
        elif "permission" in lowered:
            if not self.may_run(turn):
                return completed("interrupted")
            words, pause = ["DONE"], 0.01
        elif "whatwassaid" in lowered:
            said = [" ".join(part.get("text", "") for part in item["content"])
                    for kept in self.turns()[:-1] for item in kept["items"] if item["type"] == "userMessage"]
            words, pause = ("You said: " + " / ".join(said) + ".").split(), 0.01
        elif "whereami" in lowered:
            words, pause = ["I", "am", "in", self.folder + "."], 0.01
        elif "whichservers" in lowered:
            words, pause = which_servers(self.servers).split(), 0.01
        elif "whichsetup" in lowered:
            words, pause = self.setup.split(), 0.01
        elif re.search(r"findtool (.+)", text):
            query = re.search(r"findtool (.+)", text).group(1).strip()
            words, pause = self.find_tool(query).split(), 0.01
        elif re.search(r"calltool (\S+) (\S+) (.+)", text):
            server, tool, given = re.search(r"calltool (\S+) (\S+) (.+)", text).groups()
            words, pause = self.call_through(server, tool, {"text": given.strip()}).split(), 0.01
        elif re.search(r"editfile (\S+)", text):
            name = re.search(r"editfile (\S+)", text).group(1)
            self.edit_file(name)
            words, pause = ["Added", "zirconium", "to", name + "."], 0.01
        elif "slow" in lowered:
            words, pause = ["Working", "on", "it,", "slowly:"] + [f"step {n}." for n in range(1, 40)], 0.4
        else:
            words, pause = ("OK: " + text).split(), 0.01
        reply = "msg_" + uuid.uuid4().hex
        about = {"threadId": self.thread, "turnId": turn}
        self.notify("item/started", {**about, "item": {"type": "agentMessage", "id": reply, "text": ""}})
        for index, word in enumerate(words):
            self.notify("item/agentMessage/delta",
                        {**about, "itemId": reply, "delta": word if index == 0 else " " + word})
            if self.interrupted(pause):
                return completed("interrupted")
        item = self.keep({"type": "agentMessage", "id": reply, "text": " ".join(words)})
        self.notify("item/completed", {**about, "item": item})
        # What came in meanwhile, it answers too.
        for text in self.joined:
            item = self.keep({"type": "agentMessage", "id": "msg_" + uuid.uuid4().hex, "text": "OK: " + text})
            self.notify("item/started", {**about, "item": {**item, "text": ""}})
            self.notify("item/agentMessage/delta", {**about, "itemId": item["id"], "delta": item["text"]})
            self.notify("item/completed", {**about, "item": item})
        spent = {"totalTokens": 23947, "inputTokens": 23900, "cachedInputTokens": 0, "outputTokens": 47,
                 "reasoningOutputTokens": 0}
        self.notify("thread/tokenUsage/updated",
                    {**about, "tokenUsage": {"total": spent, "last": spent, "modelContextWindow": 475000}})
        return completed("completed")

    def run(self):
        while True:
            line = self.read_line(3600)
            if line is None:
                continue
            if line.get("method") == "turn/start" and line["params"].get("threadId") not in self.titles:
                self.turn(line)
            else:
                self.answer(line)


def name_chat(args):
    """The one-shot request that titles a chat, asked as the app does."""
    for required in ("--ephemeral", "mcp_servers={}"):
        if required not in args:
            sys.exit(f"fake-codex.py: the title request lacks {required}: {args[:-1]}")
    first = re.search(r"<first_message>\n(.*?)\n</first_message>", args[-1], re.S)
    message = first.group(1) if first else ""
    # What was asked, for the checks: one line a request in $XDG_STATE_HOME/fake-title-requests.
    state = os.environ.get("XDG_STATE_HOME")
    if state:
        with open(os.path.join(state, "fake-title-requests"), "a") as asked:
            asked.write("asked: " + (message.strip().splitlines() or [""])[0] + "\n")
    if "failtitle" in message:
        sys.exit("fake-codex.py: no title today")
    if "autoname" in message:
        print("Chat about " + " ".join(message.split()[:3]))
    else:
        # A title that is the first line, as a model might give a short message.
        print(message.strip().splitlines()[0] if message.strip() else "")


def main():
    args = sys.argv[1:]
    if args[:1] == ["--version"]:
        print(f"codex-cli {VERSION}")
    elif args[:2] == ["login", "status"]:
        if os.path.exists(os.path.join(os.environ.get("XDG_STATE_HOME", ""), "fake-codex-signed-out")):
            sys.exit("Not logged in")
        print("Logged in using ChatGPT")
    elif args[:1] == ["mcp"]:
        print("No MCP servers configured yet.")
    elif args[:1] == ["app-server"]:
        Server().run()
    elif args[:1] == ["exec"]:
        name_chat(args)
    else:
        sys.exit(f"fake-codex.py: unsupported arguments {args}")


if __name__ == "__main__":
    main()
