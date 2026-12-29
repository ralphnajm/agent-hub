#!/usr/bin/env python3
"""Seeds work from before Hub, on Claude Code and Codex, into the data of a headless app that has started once
(restart it after), for the UI checks of its move:

    seed-old-work.py XDG REPO

    ticket AH-901          to do, on Claude Code with no model
    ticket AH-902          to do, on Codex's GPT-6.2 Sol at an effort only Codex has
    ticket AH-903          done, on Claude Code
    thread old-1-0         an idle chat on Claude Code's Sonnet
    thread waits-1-0       one on Codex with a message waiting for it
    thread held-1-0        one on Claude Code whose waiting message is held
    thread cut-1-0         one on Claude Code whose turn ran as the app quit
    thread 19d0000000a-1-0 the chat of the bot Keeper, which has said something

and turns both agents on, Claude Code the default one.
"""

import json
import os
import sqlite3
import sys
import time

xdg, repo = sys.argv[1:3]
data = os.path.join(xdg, "data", "agent-hub")
now = int(time.time())


def repo_key(path):
    key = 0xCBF29CE484222325
    for byte in os.fsencode(path):
        key = ((key ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{key:016x}"


db = sqlite3.connect(os.path.join(data, "hub.db"), timeout=10)


def put(kind, id, body):
    row = (kind, id, json.dumps(body), now)
    db.execute("INSERT OR REPLACE INTO entities (kind, id, body, updated_at) VALUES (?, ?, ?, ?)", row)


def thread(id, agent, title, said, folder=repo, queue=None, held=False, **more):
    meta = {"repo_key": repo_key(folder), "id": id, "agent": agent, "title": title, "title_source": "person",
            "created": now - 60, "updated": now, "session_id": f"session-{id}", "state": "idle",
            "participants": ["operator"]}
    put("thread", id, meta | more)
    items = [{"type": "user", "text": title, "attachments": [], "at": now - 60}, {"type": "agent", "text": said}]
    for index, item in enumerate(items):
        db.execute("INSERT INTO sequences (kind, owner, idx, body) VALUES ('transcript_item', ?, ?, ?)",
                   (id, index, json.dumps(item)))
    if queue:
        message = {"id": f"q-{id}", "text": queue, "attachments": [], "origin": "user"}
        put("thread_queue", id, {"repo_key": repo_key(folder), "thread": id, "held": held, "items": [message]})


def ticket(number, title, status, agent):
    put("task", f"t{number}", {
        "id": f"t{number}", "title": title, "purpose": "", "repo": repo, "agent": agent, "status": status,
        "assignee": {"type": "person", "id": "operator"}, "created_by": {"type": "operator"}, "created": now,
        "updated": now})


ticket(901, "Write the docs", "to_do", {"kind": "claude", "model": None, "effort": None})
ticket(902, "Test the docs", "to_do", {"kind": "codex", "model": "gpt-6.2-sol", "effort": "ultra"})
ticket(903, "Plan the docs", "done", {"kind": "claude", "model": "opus", "effort": None})
thread("old-1-0", "claude", "sort the notes", "Sorted by zirconium.", model="sonnet")
thread("waits-1-0", "codex", "count the notes", "Counted.", queue="and count again", model="gpt-6.2-sol")
thread("held-1-0", "claude", "name the notes", "Named.", queue="and rename them", held=True)
thread("cut-1-0", "claude", "bind the notes", "Half bound.", state="running", model="opus")
home = os.path.join(data, "bots", "keeper")
thread("19d0000000a-1-0", "claude", "watch the index", "I watch it.", folder=home)
for key, value in [("agents", ["claude", "codex", "hub"]), ("default_agent", "claude")]:
    put("settings", key, {"key": key, "value": value})
db.commit()
