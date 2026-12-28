#!/usr/bin/env python3
"""A stand-in for OpenAI as Agent Hub's own agent reaches it (`AGENT_HUB_CHATGPT_URL`):
signing in with a code, refreshing the token, the plan's usage and the model's replies.

    fake-chatgpt.py PORT FOLDER

A message `hit the limit` uses up the plan's 5-hour window for 20 s, during which every
request is refused as the real one refuses it. A message with `spend credits` in it gets its
answer with that window reported used up for 60 s; the account has credits, so what's asked
meanwhile is answered too, and noted as `charged` in `requests.log`. `search <query>` and `read <url>` have the model
call `search_web` or `read_page`, and answer with what came back once it has; a search answers
as the real one did (helper/tests/fixtures/search-chatgpt.json). Anything else is answered
`OK: <message>`. `/notes.html` is a web page to read.
No websocket: the helper goes on over HTTP.

With `limit` in FOLDER (Unix seconds), the 5-hour window is used up until then. With
`resets.json` (a list of `{"id", "title", "expires_at"}`, the last in ISO 8601), the account has
those banked resets: redeeming one takes it off the list and lifts the limit, and is noted as
`reset <id>` in `requests.log`.

In FOLDER: `secrets`, every token and account detail it gave out, a line each, none of which
may be in the app's logs; and `requests.log`, what was asked, with which token by name. It
ends by itself after two minutes without a request.
"""

import base64
import json
import os
import re
import sys
import time
from compression import zstd
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, FOLDER = int(sys.argv[1]), sys.argv[2]
FOUND = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../helper/tests/fixtures/search-chatgpt.json")
EMAIL, ACCOUNT = "private.person@example.com", "acct-private-1234"
WINDOW = 20


def note(name, line):
    with open(os.path.join(FOLDER, name), "a") as out:
        out.write(line + "\n")


def part(value):
    return base64.urlsafe_b64encode(json.dumps(value).encode()).decode()


def token(name):
    claims = {
        "https://api.openai.com/auth": {"chatgpt_account_id": ACCOUNT},
        "https://api.openai.com/profile": {"email": EMAIL},
        "name": name,
    }
    access = f"{part({'alg': 'none'})}.{part(claims)}.c2ln"
    note("secrets", access)
    return access


def named(authorization):
    try:
        claims = authorization.split(".")[1]
        return json.loads(base64.urlsafe_b64decode(claims + "==="))["name"]
    except Exception:
        return "none"


state = {"spending_until": 0, "limited_until": 0, "was_limited": False, "refresh": None, "asked": time.time(),
         "redeemed": set()}


def limited_until():
    """When the plan's limit resets: a message's, or the one `limit` sets up."""
    path = os.path.join(FOLDER, "limit")
    return max(state["limited_until"], float(open(path).read()) if os.path.exists(path) else 0)


def resets():
    path = os.path.join(FOLDER, "resets.json")
    return json.load(open(path)) if os.path.exists(path) else None


def redeem(asked):
    """Spends a reset, as the real one answers it."""
    known = resets() or []
    wanted = asked.get("credit_id") or (known[0]["id"] if known else None)
    if asked["redeem_request_id"] in state["redeemed"]:
        return "already_redeemed"
    if not any(reset["id"] == wanted for reset in known):
        return "no_credit"
    if time.time() >= limited_until():
        return "nothing_to_reset"
    state["redeemed"].add(asked["redeem_request_id"])
    with open(os.path.join(FOLDER, "resets.json"), "w") as out:
        json.dump([reset for reset in known if reset["id"] != wanted], out)
    with open(os.path.join(FOLDER, "limit"), "w") as out:
        out.write("0")
    state["limited_until"] = 0
    note("requests.log", f"reset {wanted}")
    return "reset"


def grant(name, expires_in):
    refresh = f"refresh-private-{name}"
    note("secrets", refresh)
    state["refresh"] = refresh
    return {"access_token": token(name), "refresh_token": refresh, "expires_in": expires_in}


def usage():
    limited = time.time() < limited_until()
    spending = time.time() < state["spending_until"]
    until = state["spending_until"] if spending else limited_until()
    reset = int(until) if limited or spending else int(time.time()) + 18000
    window = {"used_percent": 100 if limited or spending else 7, "limit_window_seconds": 18000, "reset_at": reset}
    counted = {} if resets() is None else {"rate_limit_reset_credits": {"available_count": len(resets())}}
    return {
        **counted,
        "user_id": "user-private",
        "account_id": ACCOUNT,
        "email": EMAIL,
        "plan_type": "plus",
        "rate_limit": {"allowed": not limited, "limit_reached": limited, "primary_window": window},
        "credits": {"has_credits": spending, "unlimited": False, "balance": "9" if spending else "0"},
    }


def said(body):
    for item in reversed(body.get("input", [])):
        if item.get("role") == "user":
            content = item.get("content", "")
            if isinstance(content, str):
                return content
            return "".join(block.get("text", "") for block in content)
    return ""


def result(body):
    """What the tool the model last called gave back, when that's the newest there is."""
    last = (body.get("input") or [{}])[-1]
    return str(last.get("output", "")) if last.get("type") == "function_call_output" else None


def wanted(text):
    """The tool a message asks the model to call, and its arguments."""
    what, _, rest = text.partition(" ")
    if what == "search" and rest:
        return "search_web", {"query": rest}
    if what == "read" and rest:
        return "read_page", {"url": rest}
    return None


def calls(name, arguments, number):
    item = {"type": "function_call", "id": f"fc_{number}", "call_id": f"call_{number}", "name": name}
    done = {**item, "arguments": json.dumps(arguments), "status": "completed"}
    usage_ = {"input_tokens": 10, "output_tokens": 2, "total_tokens": 12, "input_tokens_details": {"cached_tokens": 0}}
    return [
        {"type": "response.output_item.added", "output_index": 0, "item": {**item, "arguments": ""}},
        {"type": "response.output_item.done", "output_index": 0, "item": done},
        {"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "usage": usage_}},
    ]


def events(text):
    item = {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed"}
    part_ = {"type": "output_text", "text": text, "annotations": []}
    usage_ = {"input_tokens": 10, "output_tokens": 2, "total_tokens": 12, "input_tokens_details": {"cached_tokens": 0}}
    return [
        {"type": "response.output_item.added", "output_index": 0, "item": {**item, "status": "in_progress", "content": []}},
        {"type": "response.content_part.added", "output_index": 0, "content_index": 0, "part": {**part_, "text": ""}},
        {"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": text},
        {"type": "response.output_item.done", "output_index": 0, "item": {**item, "content": [part_]}},
        {"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "usage": usage_}},
    ]


class OpenAI(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self, status, body, kind="application/json", headers=()):
        data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        self.send_response(status)
        for name, value in [("content-type", kind), ("content-length", str(len(data))), *headers]:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def read(self):
        data = self.rfile.read(int(self.headers.get("content-length", 0)))
        if self.headers.get("content-encoding") == "zstd":
            data = zstd.decompress(data)
        return data.decode()

    def do_GET(self):
        state["asked"] = time.time()
        if self.path == "/backend-api/wham/usage":
            note("requests.log", f"usage {named(self.headers.get('authorization', ''))}")
            return self.answer(200, usage())
        if self.path == "/backend-api/wham/rate-limit-reset-credits":
            listed = [{**reset, "reset_type": "codex_rate_limits", "status": "available",
                       "granted_at": "2026-01-01T00:00:00Z", "profile_user_id": EMAIL} for reset in resets() or []]
            return self.answer(200, {"credits": listed, "available_count": len(listed)})
        if self.path == "/notes.html":
            page = '<title>Release notes</title><h1>Changes</h1><p>The page says <a href="/more">more</a>.</p>'
            return self.answer(200, page, "text/html")
        # The websocket's upgrade: refused.
        self.answer(404, "")

    def do_POST(self):
        state["asked"] = time.time()
        body = self.read()
        if self.path == "/api/accounts/deviceauth/usercode":
            return self.answer(200, {"device_auth_id": "device", "user_code": "ABCD-1234", "interval": 0})
        if self.path == "/api/accounts/deviceauth/token":
            return self.answer(200, {"authorization_code": "code", "code_verifier": "verifier"})
        if self.path == "/oauth/token":
            form = dict(pair.split("=", 1) for pair in body.split("&"))
            if form["grant_type"] == "authorization_code":
                # Spent at once, so the first turn refreshes it.
                return self.answer(200, grant("first", 1))
            if form.get("refresh_token") != state["refresh"]:
                note("requests.log", "refresh reused")
                return self.answer(401, {"error": {"code": "refresh_token_reused"}})
            note("requests.log", "refresh")
            return self.answer(200, grant("second", 3600))
        if self.path == "/backend-api/wham/rate-limit-reset-credits/consume":
            return self.answer(200, {"code": redeem(json.loads(body)), "windows_reset": 2})
        if self.path == "/backend-api/codex/alpha/search":
            asked = json.loads(body)
            query = asked["commands"]["search_query"][0]["q"]
            note("requests.log", f"search {named(self.headers.get('authorization', ''))} {query!r}")
            with open(FOUND) as found:
                return self.answer(200, found.read())
        if self.path != "/backend-api/codex/responses":
            return self.answer(404, "")
        parsed = json.loads(body)
        text = said(parsed)
        note("requests.log", f"responses {named(self.headers.get('authorization', ''))} {text[:40]!r}")
        if text == "hit the limit" and not state["was_limited"]:
            state["was_limited"], state["limited_until"] = True, time.time() + WINDOW
        if time.time() < limited_until():
            error = {
                "type": "usage_limit_reached",
                "message": "The usage limit has been reached",
                "plan_type": "plus",
                "resets_at": int(limited_until()),
            }
            return self.answer(429, {"error": error})
        # Past the limit, the account's credits pay: a request the app was to hold.
        if time.time() < state["spending_until"]:
            note("requests.log", f"charged {text[:40]!r}")
        elif "spend credits" in text:
            state["spending_until"] = int(time.time()) + 60
        reply = "Stand-in chat" if "Write a short title" in text else f"OK: {text}"
        output, tool = result(parsed), wanted(text)
        if tool and output is None and reply != "Stand-in chat":
            sent = calls(*tool, len(parsed["input"]))
        else:
            if tool and output is not None:
                # The first source the result names, as a model cites it.
                cited = re.search(r"(?:^1\. |Source: )(\S.*)$", output, re.M)
                reply = f"Found it: {cited.group(1) if cited else output[:200]}"
            sent = events(reply)
        stream = "".join(f"data: {json.dumps(event)}\n\n" for event in sent)
        spending = time.time() < state["spending_until"]
        headers = [
            ("x-codex-primary-used-percent", "100" if spending else "7"),
            ("x-codex-primary-window-minutes", "300"),
        ]
        if spending:
            headers.append(("x-codex-primary-reset-at", str(state["spending_until"])))
            headers += [("x-codex-credits-has-credits", "True"), ("x-codex-credits-unlimited", "False")]
        self.answer(200, stream, "text/event-stream", headers)


server = ThreadingHTTPServer(("127.0.0.1", PORT), OpenAI)
server.timeout = 5
while time.time() - state["asked"] < 120 and os.path.isdir(FOLDER):
    server.handle_request()
