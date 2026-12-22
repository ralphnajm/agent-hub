#!/usr/bin/env python3
"""A stand-in for Agent Hub's own agent (`agent-hub-pi`): one turn a process,
as `helper/src/protocol.ts` has it. A word in the message picks the turn:

- `race`: settles as soon as a message is sent into it, without answering that
- `take`: takes that message in, and replies to both
- `slow`: works until it's stopped
- `die`: ends without settling
- `fail`: settles with an error
- anything else: replies `OK: <message>`

Each prompt is added to `hub-prompts.jsonl` in the folder it works in, with its process.
"""

import json
import os
import sys


def say(message):
    print(json.dumps(message), flush=True)


def hear():
    line = sys.stdin.readline()
    return json.loads(line) if line else None


def reply(text):
    say({"type": "text_start"})
    say({"type": "text", "delta": text})


def turn():
    opened, prompt = hear(), hear()
    if not opened or not prompt:
        return
    text = prompt["text"]
    with open(os.path.join(opened["cwd"], "hub-prompts.jsonl"), "a") as log:
        log.write(json.dumps({"text": text, "pid": os.getpid(), "session": opened.get("sessionId")}) + "\n")
    model = {"id": "fake/echo", "name": "Echo", "efforts": []}
    say({"type": "ready", "sessionId": opened.get("sessionId", "hub-session"), "model": "fake/echo", "models": [model]})
    if "die" in text:
        sys.exit(3)
    if "fail" in text:
        say({"type": "settled", "error": "The fake model failed"})
    elif any(word in text for word in ["race", "take", "slow"]):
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
