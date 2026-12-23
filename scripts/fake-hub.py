#!/usr/bin/env python3
"""A stand-in for Agent Hub's own agent (`agent-hub-pi`): one turn a process,
as `helper/src/protocol.ts` has it. A word in the message picks the turn:

- `race`: settles as soon as a message is sent into it, without answering that
- `take`: takes that message in, and replies to both
- `slow`: works until it's stopped
- `die`: ends without settling
- `fills`, first in the message, in a bot's thread: hands over as the helper does before compacting, waiting for
  the app's answer, which it adds to `hub-handoffs.jsonl`, and replies `OK: <message>`
- `lost`, first in the message: ends before the message is in the conversation
- `fail`: settles with an error
- `hit the limit`, first in the message: the ChatGPT plan refuses it until an hour from now
- `charged`, first in the message: Claude answers, but charges usage credits, until an hour from now
- `refused`, first in the message: Claude's plan refuses it until an hour from now
- `on go`, first in the message: says nothing until a file `go` is in its folder, then does what the rest says
- `expired`, first in the message: asks for a new token, and replies with what it got
- `call <name> <JSON arguments>`: calls that tool of the app's, and replies with what it answers
- anything else: replies `OK: <message>`

Its conversation is an entry each for the message and the reply, after a first one that's neither.

Each prompt is added to `hub-prompts.jsonl` in the folder it works in, with its process, the
model and the messages of the entries it was given.
"""

import json
import os
import sys
import time


def say(message):
    print(json.dumps(message), flush=True)


def hear():
    line = sys.stdin.readline()
    return json.loads(line) if line else None


entries = []


def add(kind, **more):
    entry = {"type": kind, "id": os.urandom(4).hex(), "parentId": entries[-1]["id"] if entries else None, **more}
    entries.append(entry)
    say({"type": "entry", "format": 3, "entry": entry})


def add_message(role, text):
    add("message", message={"role": role, "content": text})


def reply(text):
    say({"type": "text_start"})
    say({"type": "text", "delta": text})
    add_message("assistant", text)


def turn():
    opened, prompt = hear(), hear()
    if not opened or not prompt:
        return
    text = prompt["text"]
    entries.extend(opened["entries"])
    before = [entry["message"]["content"] for entry in entries if entry["type"] == "message"]
    with open(os.path.join(opened["cwd"], "hub-prompts.jsonl"), "a") as log:
        log.write(json.dumps({"text": text, "pid": os.getpid(), "session": opened.get("sessionId"),
                              "model": opened.get("model"), "before": before, "cwd": os.getcwd(),
                              "system": opened["systemPrompt"], "bot": (opened.get("bot") or {}).get("prompt"),
                              "handoff": (opened.get("bot") or {}).get("handoff", {}).get("due"),
                              "readOnly": opened.get("readOnly"),
                              "tools": [tool["name"] for tool in opened["tools"]],
                              }) + "\n")
    models = [{"id": f"fake/{name.lower()}", "name": name, "efforts": []} for name in ("Echo", "Small")]
    say({"type": "ready", "sessionId": opened.get("sessionId", "hub-session"), "model": opened.get("model", "fake/echo"),
         "models": models})
    if not entries:
        add("model_change")
    if text.startswith("lost"):
        sys.exit(3)
    add_message("user", text)
    # A handoff quotes the conversation: a word in that picks nothing.
    picks = "" if text.startswith("Agent Hub: you're continuing") else text
    if picks.startswith("on go "):
        picks = picks.removeprefix("on go ")
        while not os.path.exists(os.path.join(opened["cwd"], "go")):
            time.sleep(0.02)
    if picks.startswith("hit the limit"):
        until = int(time.time()) + 3600
        window = {"id": "primary", "usedPercent": 100, "minutes": 300, "resetsAt": until}
        say({"type": "limits", "limits": {"plan": "plus", "windows": [window], "limited": True, "until": until}})
        say({"type": "settled", "error": "You have hit your ChatGPT usage limit (plus plan)."})
    elif picks.startswith("charged"):
        until = int(time.time()) + 3600
        say({"type": "limits", "provider": "claude-code", "limits": {"windows": [], "limited": False},
             "charged": {"until": until}})
        say({"type": "settled", "error": "Claude Code billing: a request was charged to Claude usage credits."})
    elif picks.startswith("refused"):
        until = int(time.time()) + 3600
        window = {"id": "five_hour", "label": "5-hour", "usedPercent": 100, "resetsAt": until}
        say({"type": "limits", "provider": "claude-code",
             "limits": {"windows": [window], "limited": True, "until": until}})
        say({"type": "settled", "error": "Claude Code plan limit (quota exceeded)."})
    elif picks.startswith("expired"):
        say({"type": "token_needed", "provider": "openai-codex", "refused": 1})
        answer = hear()
        reply(f"{answer['type']}: {answer.get('error', '')}")
        say({"type": "settled"})
    elif picks.startswith("fills"):
        # As before a compaction, mid-turn: nothing of the handoff itself is told, only that it was written.
        say({"type": "handoff", "text": "Carry on: watch the index."})
        answer = hear()
        if not answer or answer.get("type") != "handoff_done":
            return
        with open(os.path.join(opened["cwd"], "hub-handoffs.jsonl"), "a") as log:
            log.write(json.dumps(answer) + "\n")
    elif "die" in picks:
        sys.exit(3)
    if picks.startswith("call "):
        _, name, args = picks.split(" ", 2)
        call = {"id": "call-1", "name": name, "args": json.loads(args)}
        say({"type": "tool_start", **call})
        say({"type": "tool_call", **call})
        while (message := hear()) and message["type"] not in ("tool_result", "abort"):
            pass
        if not message or message["type"] == "abort":
            say({"type": "tool_cancel", "id": "call-1"})
            say({"type": "settled", "error": "Stopped"})
            return
        said, failed = message["content"][0]["text"], message["isError"]
        say({"type": "tool_end", "id": message["id"], "output": said, "isError": failed})
        reply(("Refused: " if failed else "Heard: ") + said)
        say({"type": "settled"})
    elif "fail" in picks:
        say({"type": "settled", "error": "The fake model failed"})
    elif any(word in picks for word in ["race", "take", "slow"]):
        reply("Working on it")
        while message := hear():
            if message["type"] == "abort":
                say({"type": "settled", "error": "Stopped"})
                break
            if message["type"] == "steer" and "race" in text:
                say({"type": "settled"})
                break
            if message["type"] == "steer" and "take" in text:
                say({"type": "steered", "id": message["id"], "taken": True})
                add_message("user", message["text"])
                reply("Took: " + message["text"])
                say({"type": "settled"})
                break
    else:
        reply("OK: " + text)
        say({"type": "usage", "tokens": 10, "costUsd": 0, "context": {"used": 10, "max": 100}})
        say({"type": "settled"})
    # The app has let go of this process by now: nothing it says from here on is heard.
    say({"type": "text", "delta": "late"})


if sys.argv[1:] == ["--version"]:
    print("1.11.0 (pi)")
elif sys.argv[1:] == ["--models"]:
    print("[]")
else:
    turn()
