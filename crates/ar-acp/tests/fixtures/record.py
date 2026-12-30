"""Records ACP sessions the way Agent Hub drives them, against a stand-in model on this machine.

    record.py claude|codex ADAPTER_JS AGENT_PROGRAM WORK_FOLDER OUT_FOLDER [SESSION...]

ADAPTER_JS is the installed ACP adapter's `dist/index.js` and AGENT_PROGRAM the `claude` or `codex`
it runs. Everything else is made fresh in WORK_FOLDER: a home, a demo repo and the model's log. The
agent never sees the user's own home, settings or sign-in. Each line of a recording is a line of the
session: {"to": …} to the agent, {"from": …} from it, {"restart": true} where a new process starts.
"""
import json, os, pathlib, re, shutil, socket, subprocess, sys, threading, time

WHO, ADAPTER, PROGRAM, WORK, OUT = sys.argv[1], *map(os.path.abspath, sys.argv[2:6])
HERE = pathlib.Path(__file__).resolve().parent
HOME, REPO, EXTRA = f"{WORK}/home", f"{WORK}/demo", f"{WORK}/pad"
CLAUDE = WHO == "claude"
FULL, AUTO = ("bypassPermissions", "auto") if CLAUDE else ("agent-full-access", "agent")
EFFORT = "effort" if CLAUDE else "reasoning_effort"


def fresh():
    shutil.rmtree(WORK, ignore_errors=True)
    for folder in (HOME, REPO, EXTRA, f"{HOME}/.codex", f"{HOME}/.claude"):
        os.makedirs(folder)
    pathlib.Path(REPO, "notes.txt").write_text("one\ntwo\nthree\n")
    subprocess.run(["git", "init", "-q", REPO], check=True)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def environment(port, plan):
    env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", "TZ": "UTC", "USER": "user", "HOME": HOME, "NO_BROWSER": "1"}
    if CLAUDE:
        env |= {"ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}", "CLAUDE_CODE_EXECUTABLE": PROGRAM,
                "DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        # A plan's limits are only reported for a plan's sign-in: a made-up token, with every other way out shut.
        env |= {"CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake", "HTTPS_PROXY": "http://127.0.0.1:9",
                "NO_PROXY": "127.0.0.1"} if plan else {"ANTHROPIC_API_KEY": "sk-fake"}
    else:
        env |= {"PROBE_KEY": "x", "CODEX_PATH": PROGRAM}
        pathlib.Path(HOME, ".codex/config.toml").write_text(
            f'model="gpt-6.2-sol"\nmodel_provider="demo"\nmodel_reasoning_summary="detailed"\n[tools.update_plan]\nenabled=true\n[model_providers.demo]\nname="demo"\n'
            f'base_url="http://127.0.0.1:{port}/v1"\nwire_api="responses"\nenv_key="PROBE_KEY"\n')
    return env


class Agent:
    """One recording: a process at a time, and what was said to and by it."""

    def __init__(self, env):
        self.env, self.lines, self.updates, self.sid, self.n = env, [], [], None, 0
        self.lock = threading.Condition()
        self.start()

    def start(self):
        self.answers = {}
        self.p = subprocess.Popen(["node", ADAPTER], env=self.env, cwd=REPO, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=open(f"{WORK}/stderr", "a"), text=True, bufsize=1, start_new_session=True)
        self.reader = threading.Thread(target=self.read, args=(self.p,), daemon=True)
        self.reader.start()
        info = {"name": "agent-hub", "title": "Agent Hub", "version": "0"}
        capabilities = {"session": {"rewind": {}}, "elicitation": {"form": {}}}
        self.initialized = self.call("initialize", {"protocolVersion": 2, "info": info, "capabilities": capabilities})

    def send(self, message):
        with self.lock:
            self.lines.append({"to": message})
            self.p.stdin.write(json.dumps(message) + "\n")
            self.p.stdin.flush()

    def read(self, process):
        for line in process.stdout:
            message = json.loads(line)
            with self.lock:
                self.lines.append({"from": message})
                if "method" not in message:
                    self.answers[message["id"]] = message
                elif message["method"] == "session/update":
                    self.updates.append(message["params"]["update"])
                self.lock.notify_all()
            if "method" in message and "id" in message:
                self.reply(message)

    def reply(self, message):
        params = message["params"]
        if message["method"] == "session/request_permission":
            kind = "reject_once" if self.deny else "allow_once"
            option = next(o for o in params["options"] if o["kind"] == kind)
            result = {"outcome": {"outcome": "selected", "optionId": option["optionId"]}}
        elif message["method"] == "elicitation/create":
            # The first question by its second option, the next by its first and in words.
            result = {"action": "accept", "content": {"question_0": "Blue", "question_1": ["S"], "question_1_custom": "XL"}}
        else:
            raise SystemExit(f"Unexpected request: {message}")
        time.sleep(0.2)
        self.send({"jsonrpc": "2.0", "id": message["id"], "result": result})

    deny = False

    def ask(self, method, params):
        self.n += 1
        self.send({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params})
        return self.n

    def wait(self, what, timeout=60):
        with self.lock:
            if not self.lock.wait_for(what, timeout):
                raise SystemExit(f"Timed out; the last lines: {self.lines[-3:]}")

    def answer(self, request):
        self.wait(lambda: request in self.answers)
        return self.answers[request]

    def call(self, method, params):
        return self.answer(self.ask(method, params))

    def open(self, resume=None, system=None, options=(), mcp=False, extra=False, replay=False):
        params = {"cwd": REPO}
        if resume:
            params = {"sessionId": resume, **params}
        if extra:
            params["additionalDirectories"] = [EXTRA]
        if mcp:
            env = [{"name": "DEMO_TOKEN", "value": "demo-secret"}]
            params["mcpServers"] = [{"type": "stdio", "name": "agent-hub", "command": "/usr/bin/python3",
                                     "args": [str(HERE / "echo_mcp.py")], "env": env}]
        if replay:
            params["replayFrom"] = {"type": "start"}
        if system:
            params["systemPrompt"] = {"mode": "append", "content": [{"type": "text", "text": system}]}
        if options:
            started = time.time()
            self.call("session/options", {k: v for k, v in params.items() if k in ("cwd", "additionalDirectories", "sessionId")})
            print("    session/options took", round(time.time() - started, 2))
            params["configOptions"] = [{"configId": c, "type": "id", "value": v} for c, v in options]
        started = time.time()
        opened = self.call("session/resume" if resume else "session/new", params)
        print("    opening took", round(time.time() - started, 2))
        if "error" in opened:
            raise SystemExit(opened)
        self.sid = resume or opened["result"]["sessionId"]

    def prompt(self, text, *blocks):
        return self.ask("session/prompt", {"sessionId": self.sid, "prompt": [{"type": "text", "text": text}, *blocks]})

    def turn(self, text, *blocks, settle=0.5):
        since = len(self.updates)
        self.answer(self.prompt(text, *blocks))
        self.idle(since)
        time.sleep(settle)

    def idle(self, since):
        self.wait(lambda: any(u.get("state") == "idle" and "stopReason" in u for u in self.updates[since:]))

    def seen(self, since, kind, **fields):
        def found():
            return any(u["sessionUpdate"] == kind and all(u.get(k) == v for k, v in fields.items()) for u in self.updates[since:])
        self.wait(found)

    def set(self, option, value):
        self.call("session/set_config_option", {"sessionId": self.sid, "configId": option, "type": "id", "value": value})

    def cancel(self):
        self.send({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.sid}})

    def close(self):
        self.p.stdin.close()
        self.p.wait(20)
        self.reader.join(5)

    def restart(self):
        self.close()
        self.lines.append({"restart": True})
        self.start()


MODELS = ("sonnet", "opus") if CLAUDE else ("gpt-6.2-sol", "gpt-6.3-astra")


def turn(a):
    a.open(system="You are a demo.", options=[("model", MODELS[0]), (EFFORT, "high"), ("mode", FULL)], mcp=True, extra=True)
    a.turn("hello")
    a.turn("DO-THINK")
    a.set("model", MODELS[1])
    a.set(EFFORT, "medium")
    a.set("mode", AUTO)
    a.turn("again")


def tools(a):
    a.open(mcp=True)
    if not CLAUDE:
        # In its Auto mode Codex reviews what it asks itself; this one asks the user.
        a.set("mode", "workspace-write")
    a.turn("DO-BASH")
    a.turn("DO-MCP")
    a.deny = True
    a.turn("DO-BASH again")


def failed_command(a):
    a.open()
    a.turn("DO-EXIT")


def read(a):
    a.open()
    a.turn("DO-READ")


def edit(a):
    a.open(options=[("mode", FULL)])
    # Claude Code edits only a file it has read.
    if CLAUDE:
        a.turn("DO-READ")
    a.turn("DO-EDIT")


def edit_asks(a):
    a.open()
    a.set("mode", "workspace-write")
    a.deny = True
    a.turn("DO-OUTSIDE")


def plan(a):
    # Codex's newer models plan from the code they run, if at all; this one calls the tool.
    a.open(options=[] if CLAUDE else [("model", "gpt-5.5")])
    a.turn("DO-PLAN")


def question(a):
    a.open()
    a.turn("DO-ASK")


def errors(a):
    a.open()
    a.turn("DO-FAIL")
    a.turn("DO-LIMIT", settle=2)
    a.turn("after")


def interrupt(a):
    a.open()
    since = len(a.updates)
    first = a.prompt("DO-SLOW")
    a.seen(since, "agent_message_chunk")
    a.cancel()
    a.answer(first)
    a.idle(since)
    time.sleep(0.5)
    a.turn("after")


def steer(a):
    a.open()
    since = len(a.updates)
    a.answer(a.prompt("DO-SLEEP"))
    a.seen(since, "state_update", state="running")
    a.wait(lambda: any(u["sessionUpdate"] == "tool_call_update" for u in a.updates[since:]))
    time.sleep(1)
    steered = a.prompt("also this")
    if CLAUDE:
        back = a.prompt("not this")
        time.sleep(0.5)
        a.send({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": back}})
        a.answer(back)
    a.answer(steered)
    a.idle(since)
    time.sleep(1)


def background(a):
    a.open()
    since = len(a.updates)
    a.turn("DO-BACKGROUND", settle=0)
    if CLAUDE:
        # It goes on by itself once the command ends.
        a.wait(lambda: sum(u.get("state") == "idle" and "stopReason" in u for u in a.updates[since:]) > 1)
    else:
        time.sleep(4)


def resume(a):
    a.open()
    a.turn("one")
    a.restart()
    a.open(resume=a.sid)
    a.turn("two")


def rewind(a):
    a.open()
    a.turn("one")
    a.turn("two")
    a.turn("three")
    a.restart()
    since = len(a.updates)
    a.open(resume=a.sid, replay=True)
    time.sleep(1)
    # Back to before "two": the second user message, whose cursor is the first that can rewind.
    cursor = next(u for u in a.updates[since:] if u["sessionUpdate"] == "cursor_update" and "rewind" in u["capabilities"])
    a.call("session/rewind", {"sessionId": a.sid, "cursorId": cursor["cursorId"]})
    a.turn("two again")


def compact(a):
    a.open()
    a.turn("one")
    a.turn("two")
    a.turn("/compact", settle=1)
    a.turn("three")


def image(a):
    a.open()
    pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
    a.turn("look", {"type": "image", "data": pixel, "mimeType": "image/png"})


def subagent(a):
    a.open()
    a.turn("DO-AGENT", settle=3)


SESSIONS = {"turn": turn, "tools": tools, "edit": edit, "plan": plan, "errors": errors, "interrupt": interrupt, "steer": steer,
            "background": background, "resume": resume, "rewind": rewind, "compact": compact, "image": image,
            **({"question": question, "read": read, "subagent": subagent} if CLAUDE else {"failed-command": failed_command, "edit-asks": edit_asks})}

os.makedirs(OUT, exist_ok=True)
for name in sys.argv[6:] or SESSIONS:
    print(name)
    fresh()
    port = free_port()
    model = subprocess.Popen([sys.executable, str(HERE / "model.py"), str(port), f"{WORK}/model.log", REPO])
    time.sleep(0.5)
    try:
        agent = Agent(environment(port, plan=name == "errors"))
        SESSIONS[name](agent)
        agent.close()
    finally:
        model.kill()
        if "agent" in globals() and agent.p.poll() is None:
            agent.p.kill()
    with open(f"{OUT}/{name}.jsonl", "w") as out:
        out.writelines(json.dumps(line) + "\n" for line in agent.lines)
    print("   ", len(agent.lines), "lines")
