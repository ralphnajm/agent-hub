#!/usr/bin/env python3
"""Records turns of the built helper on its fake model, as the adapter's fixtures.

usage: record.py <helper> <folder to write in>
"""

import json
import os
import subprocess
import sys
import tempfile
import time

# Each turn's prompt, and what's sent once the helper has written a line with the text.
TURNS = {
    "reply": ("hello", []),
    "think": ("think", []),
    "bash": ("`echo hi`", []),
    "read": ("read notes.txt", []),
    "fail": ("fail", []),
    "steer": ("slow", [("tool_start", {"type": "steer", "id": "s1", "text": "and this"})]),
    "recall": (
        "slow",
        [
            ("tool_start", {"type": "steer", "id": "s1", "text": "and this"}),
            ("tool_start", {"type": "recall", "id": "s1"}),
        ],
    ),
    "stop": ("slow", [("tool_start", {"type": "abort"})]),
}


def record(helper, prompt, later):
    with tempfile.TemporaryDirectory() as folder:
        with open(os.path.join(folder, "notes.txt"), "w") as notes:
            notes.write("a note\n")
        env = dict(os.environ, AGENT_HUB_PI_FAKE_MODEL="1")
        turn = subprocess.Popen([helper], cwd=folder, env=env, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

        def send(message):
            turn.stdin.write(json.dumps(message) + "\n")
            turn.stdin.flush()

        agent_dir = os.path.join(folder, ".agent")
        send({"type": "open", "cwd": folder, "agentDir": agent_dir, "sessionId": "00000000-0000-4000-8000-000000000001",
              "systemPrompt": "You are Hub.", "tools": [], "entries": []})
        send({"type": "prompt", "text": prompt})
        lines = []
        for line in turn.stdout:
            lines.append(line.replace(folder, "/work"))
            said = json.loads(line)["type"]
            for when, message in list(later):
                if when == said:
                    time.sleep(0.2)
                    send(message)
            later = [step for step in later if step[0] != said]
        turn.wait()
        return lines


def main():
    helper, out = sys.argv[1:]
    for name, (prompt, later) in TURNS.items():
        with open(os.path.join(out, name + ".jsonl"), "w") as file:
            file.writelines(record(os.path.abspath(helper), prompt, later))


main()
