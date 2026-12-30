"""A stand-in for the models' APIs on this machine: Anthropic's messages and OpenAI's responses.

    model.py PORT LOG FOLDER

What it answers goes by a word in the last message the user wrote: `DO-BASH` calls the shell,
`DO-LIMIT` is refused at the plan's limit, and so on (`CALLS` and `plan`). Anything else gets a
short reply. Every request goes to LOG, to see what the agent sent.
"""
import http.server, json, socketserver, sys, time

LOG = sys.argv[2]
RESET = 1798700000  # A fixed time, so recordings don't differ by it.
PATCH = "*** Begin Patch\n*** Update File: notes.txt\n@@\n one\n-two\n+2\n three\n*** Add File: added.txt\n+new\n*** End Patch"
OUTSIDE = "*** Begin Patch\n*** Add File: /var/tmp/ar-acp-outside.txt\n+new\n*** End Patch"
QUESTIONS = [
    {"question": "Which color?", "header": "Color", "multiSelect": False,
     "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Cold"}]},
    {"question": "Which sizes?", "header": "Sizes", "multiSelect": True,
     "options": [{"label": "S", "description": "Small"}, {"label": "L", "description": "Large"}]},
]
# Claude Code's tool calls, by the word that asks for each.
CALLS = {
    "DO-BASH": ("Bash", {"command": "echo hi > /tmp/ar-acp-probe.txt; echo done", "description": "Writes a file"}),
    "DO-SLEEP": ("Bash", {"command": "sleep 4; echo woke", "description": "Sleeps"}),
    "DO-BACKGROUND": ("Bash", {"command": "sleep 2; echo ended", "description": "Sleeps", "run_in_background": True}),
    "DO-MCP": ("mcp__agent-hub__echo", {"text": "hello"}),
    "DO-ASK": ("AskUserQuestion", {"questions": QUESTIONS}),
    "DO-READ": ("Read", {"file_path": "@FOLDER@/notes.txt"}),
    "DO-EDIT": ("Edit", {"file_path": "@FOLDER@/notes.txt", "old_string": "two", "new_string": "2"}),
    "DO-AGENT": ("Agent", {"description": "Count lines", "prompt": "CHILD: DO-READ", "subagent_type": "general-purpose"}),
    "DO-PLAN": ("TodoWrite", {"todos": [{"content": "Look", "status": "completed", "activeForm": "Looking"},
                                        {"content": "Fix", "status": "in_progress", "activeForm": "Fixing"}]}),
}
# Codex's, which it makes in the code its `exec` tool runs.
CODE = {
    "DO-BASH": 'text(await tools.exec_command({cmd:"echo hi > /tmp/ar-acp-probe.txt; echo done",sandbox_permissions:"require_escalated",justification:"Write outside the folder?"}))',
    "DO-SLEEP": 'text(await tools.exec_command({cmd:"sleep 4; echo woke",yield_time_ms:20000}))',
    "DO-BACKGROUND": 'text(await tools.exec_command({cmd:"sleep 3; echo ended",yield_time_ms:300}))',
    "DO-EXIT": 'text(await tools.exec_command({cmd:"echo broken; exit 3"}))',
    "DO-MCP": 'text(await tools.mcp__agent_hub__echo({text:"hello"}))',
    "DO-OUTSIDE": "text(await tools.apply_patch(%s))" % json.dumps(OUTSIDE),
    "DO-EDIT": "text(await tools.apply_patch(%s))" % json.dumps(PATCH),
}


def text_of(content):
    if isinstance(content, str):
        return content
    return " ".join(p.get("text", "") for p in content or [] if isinstance(p, dict) and p.get("type") in ("text", "input_text"))


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def answer(self, body, code=200, headers={}):
        data = json.dumps(body).encode()
        self.send_response(code)
        for key, value in {"content-type": "application/json", "content-length": str(len(data)), **headers}.items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(data)

    def do_HEAD(self):
        self.answer({})

    def do_GET(self):
        self.answer({"data": [], "object": "list", "models": []})

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length", 0)))
        try:
            request = json.loads(raw)
        except ValueError:
            request = {}
        with open(LOG, "a") as log:
            log.write(json.dumps({"path": self.path, "body": request}) + "\n")
        try:
            if "/messages" in self.path and "count_tokens" not in self.path:
                self.anthropic(request)
            elif self.path.endswith("/responses"):
                self.openai(request)
            else:
                self.answer({"input_tokens": 100})
        except (BrokenPipeError, ConnectionResetError):
            pass  # Interrupted.

    def stream(self, headers={}):
        self.send_response(200)
        for key, value in {"content-type": "text/event-stream", "connection": "close", **headers}.items():
            self.send_header(key, value)
        self.end_headers()
        self.close_connection = True

    def event(self, kind, body):
        self.wfile.write(f"event: {kind}\ndata: {json.dumps({**body, 'type': kind})}\n\n".encode())
        self.wfile.flush()

    def anthropic(self, request):
        said, answered = "", False
        for message in request["messages"]:
            content = message["content"]
            for part in [{"type": "text", "text": content}] if isinstance(content, str) else content:
                text = part.get("text", "").strip()
                if part.get("type") == "tool_result":
                    answered = True
                elif message["role"] == "user" and text and not text.startswith("<"):
                    said, answered = text.split("</system-reminder>")[-1].strip(), False
        window = {"anthropic-ratelimit-unified-5h-utilization": "0.42", "anthropic-ratelimit-unified-5h-reset": str(RESET),
                  "anthropic-ratelimit-unified-5h-status": "allowed", "anthropic-ratelimit-unified-status": "allowed",
                  "anthropic-ratelimit-unified-reset": str(RESET)}
        if "DO-LIMIT" in said:
            return self.answer({"type": "error", "error": {"type": "rate_limit_error", "message": "Limit reached"}}, 429,
                               {**window, "x-should-retry": "false", "anthropic-ratelimit-unified-status": "rejected",
                                "anthropic-ratelimit-unified-5h-status": "rejected",
                                "anthropic-ratelimit-unified-5h-utilization": "1.0",
                                "anthropic-ratelimit-unified-representative-claim": "five_hour"})
        if "DO-FAIL" in said:
            error = {"type": "invalid_request_error", "message": "The request was refused"}
            return self.answer({"type": "error", "error": error}, 400, {"x-should-retry": "false"})
        if not request.get("stream"):
            return self.answer({"id": "m", "type": "message", "role": "assistant", "model": request["model"],
                                "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                                "usage": {"input_tokens": 1, "output_tokens": 1}})
        tools = [tool["name"] for tool in request.get("tools", [])]
        call = next((c for word, c in CALLS.items() if word in said), None)
        # A tool Claude Code keeps back until it's searched for can be called all the same.
        if answered or not tools:
            call = None
        self.stream(window)
        usage = {"input_tokens": 1000, "output_tokens": 1}
        self.event("message_start", {"message": {"id": f"m{time.time_ns()}", "type": "message", "role": "assistant",
                                                 "model": request["model"], "content": [], "stop_reason": None, "usage": usage}})
        if call:
            name, arguments = call
            body = json.dumps(arguments).replace("@FOLDER@", FOLDER)
            self.event("content_block_start", {"index": 0, "content_block": {"type": "tool_use", "id": f"tu{time.time_ns()}", "name": name, "input": {}}})
            self.event("content_block_delta", {"index": 0, "delta": {"type": "input_json_delta", "partial_json": body}})
        elif "DO-THINK" in said:
            self.event("content_block_start", {"index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}})
            for part in ("Let me ", "see."):
                self.event("content_block_delta", {"index": 0, "delta": {"type": "thinking_delta", "thinking": part}})
            self.event("content_block_delta", {"index": 0, "delta": {"type": "signature_delta", "signature": "c2ln"}})
            self.event("content_block_stop", {"index": 0})
        if not call:
            index = 1 if "DO-THINK" in said else 0
            self.event("content_block_start", {"index": index, "content_block": {"type": "text", "text": ""}})
            for part in self.reply(said, len(request["messages"])):
                self.event("content_block_delta", {"index": index, "delta": {"type": "text_delta", "text": part}})
            self.event("content_block_stop", {"index": index})
        else:
            self.event("content_block_stop", {"index": 0})
        self.event("message_delta", {"delta": {"stop_reason": "tool_use" if call else "end_turn"}, "usage": {"output_tokens": 9}})
        self.event("message_stop", {})

    def reply(self, said, count):
        if "DO-SLOW" in said:
            for word in range(40):
                yield f"w{word} "
                time.sleep(0.3)
        else:
            yield "Reply to "
            yield f"[{said[-40:]}]"

    def openai(self, request):
        items = request.get("input", [])
        said, answered = "", False
        for item in items:
            if item.get("role") == "user":
                said, answered = text_of(item.get("content")), False
            elif item.get("type", "").endswith("_output"):
                answered = True
        window = {"x-codex-primary-used-percent": "42", "x-codex-primary-window-minutes": "300",
                  "x-codex-primary-reset-at": str(RESET)}
        if "DO-LIMIT" in said:
            error = {"type": "usage_limit_reached", "message": "Limit reached", "resets_at": RESET, "plan_type": "plus"}
            return self.answer({"error": error}, 429, {**window, "x-codex-primary-used-percent": "100"})
        if "DO-FAIL" in said:
            return self.answer({"error": {"message": "The request was refused", "type": "invalid_request_error"}}, 400)
        code = None if answered else next((c for word, c in CODE.items() if word in said), None)
        self.stream(window)
        self.event("response.created", {"response": {"id": "r1"}})
        # The models that plan call the tool for it themselves.
        plans = "DO-PLAN" in said and not answered and "update_plan" in [t.get("name") for t in request.get("tools", [])]
        if plans:
            steps = [{"step": "Look", "status": "completed"}, {"step": "Fix", "status": "in_progress"}, {"step": "Check", "status": "pending"}]
            item = {"type": "function_call", "id": "f1", "call_id": f"c{time.time_ns()}", "name": "update_plan",
                    "arguments": json.dumps({"plan": steps})}
        elif code:
            item = {"type": "custom_tool_call", "id": f"f{time.time_ns()}", "call_id": f"c{time.time_ns()}", "name": "exec",
                    "namespace": "functions", "input": code}
        else:
            if "DO-THINK" in said:
                thought = {"type": "reasoning", "id": f"t{time.time_ns()}", "summary": []}
                self.event("response.output_item.added", {"output_index": 0, "item": thought})
                self.event("response.reasoning_summary_part.added", {"item_id": thought["id"], "output_index": 0, "summary_index": 0, "part": {"type": "summary_text", "text": ""}})
                for part in ("Let me ", "see."):
                    self.event("response.reasoning_summary_text.delta", {"item_id": thought["id"], "output_index": 0, "summary_index": 0, "delta": part})
                thought = {**thought, "summary": [{"type": "summary_text", "text": "Let me see."}]}
                self.event("response.output_item.done", {"output_index": 0, "item": thought})
            item = {"type": "message", "id": f"i{time.time_ns()}", "role": "assistant", "content": []}
            self.event("response.output_item.added", {"output_index": 0, "item": item})
            whole = ""
            for part in self.reply(said, len(items)):
                whole += part
                self.event("response.output_text.delta", {"item_id": item["id"], "output_index": 0, "content_index": 0, "delta": part})
            item = {**item, "content": [{"type": "output_text", "text": whole}]}
        self.event("response.output_item.done", {"output_index": 0, "item": item})
        usage = {"input_tokens": 1000, "input_tokens_details": None, "output_tokens": 9, "output_tokens_details": None, "total_tokens": 1009}
        self.event("response.completed", {"response": {"id": "r1", "usage": usage}})


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


FOLDER = sys.argv[3]
Server(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
