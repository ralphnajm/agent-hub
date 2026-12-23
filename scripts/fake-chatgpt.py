#!/usr/bin/env python3
"""A stand-in for OpenAI as Agent Hub's own agent reaches it (`AGENT_HUB_CHATGPT_URL`):
signing in with a code, refreshing the token, the plan's usage and the model's replies.

    fake-chatgpt.py PORT FOLDER

A message `hit the limit` uses up the plan's 5-hour window for 20 s, during which every
request is refused as the real one refuses it. Anything else is answered `OK: <message>`.
No websocket: the helper goes on over HTTP.

In FOLDER: `secrets`, every token and account detail it gave out, a line each, none of which
may be in the app's logs; and `requests.log`, what was asked, with which token by name. It
ends by itself after two minutes without a request.
"""

import base64
import json
import os
import sys
import time
from compression import zstd
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, FOLDER = int(sys.argv[1]), sys.argv[2]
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


state = {"limited_until": 0, "was_limited": False, "refresh": None, "asked": time.time()}


def grant(name, expires_in):
    refresh = f"refresh-private-{name}"
    note("secrets", refresh)
    state["refresh"] = refresh
    return {"access_token": token(name), "refresh_token": refresh, "expires_in": expires_in}


def usage():
    limited = time.time() < state["limited_until"]
    reset = int(state["limited_until"]) if limited else int(time.time()) + 18000
    window = {"used_percent": 100 if limited else 7, "limit_window_seconds": 18000, "reset_at": reset}
    return {
        "user_id": "user-private",
        "account_id": ACCOUNT,
        "email": EMAIL,
        "plan_type": "plus",
        "rate_limit": {"allowed": not limited, "limit_reached": limited, "primary_window": window},
        "credits": {"has_credits": False, "unlimited": False, "balance": "0"},
    }


def said(body):
    for item in reversed(body.get("input", [])):
        if item.get("role") == "user":
            content = item.get("content", "")
            if isinstance(content, str):
                return content
            return "".join(block.get("text", "") for block in content)
    return ""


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
        if self.path != "/backend-api/codex/responses":
            return self.answer(404, "")
        text = said(json.loads(body))
        note("requests.log", f"responses {named(self.headers.get('authorization', ''))} {text[:40]!r}")
        if text == "hit the limit" and not state["was_limited"]:
            state["was_limited"], state["limited_until"] = True, time.time() + WINDOW
        if time.time() < state["limited_until"]:
            error = {
                "type": "usage_limit_reached",
                "message": "The usage limit has been reached",
                "plan_type": "plus",
                "resets_at": int(state["limited_until"]),
            }
            return self.answer(429, {"error": error})
        reply = "Stand-in chat" if "Write a short title" in text else f"OK: {text}"
        stream = "".join(f"data: {json.dumps(event)}\n\n" for event in events(reply))
        headers = [("x-codex-primary-used-percent", "7"), ("x-codex-primary-window-minutes", "300")]
        self.answer(200, stream, "text/event-stream", headers)


server = ThreadingHTTPServer(("127.0.0.1", PORT), OpenAI)
server.timeout = 5
while time.time() - state["asked"] < 120 and os.path.isdir(FOLDER):
    server.handle_request()
