#!/usr/bin/env python3
"""Seeds threads with scratch pads, for the UI checks of their clean-up, into the
data of a headless app that has started once (restart it after):

    seed-scratch-pads.py XDG REPO

Each pad has a build, `target/app`, and a document, `notes.md`. Their threads:

    aa-1-0   its ticket was closed long ago: the build may go
    bb-1-0   its ticket was closed just now
    cc-1-0   its ticket was closed long ago, and a comment names the pad
    dd-1-0   a chat with no ticket
"""

import json
import os
import sqlite3
import sys
import time

xdg, repo = sys.argv[1:3]
data = os.path.join(xdg, "data", "agent-hub")
key = 0xCBF29CE484222325
for byte in os.fsencode(repo):
    key = ((key ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
key = f"{key:016x}"
now = int(time.time())
old = now - 30 * 86400

db = sqlite3.connect(os.path.join(data, "hub.db"), timeout=10)


def put(kind, id, body):
    db.execute("INSERT INTO entities (kind, id, body, updated_at) VALUES (?, ?, ?, ?)", (kind, id, json.dumps(body), now))


for number, (thread, closed) in enumerate([("aa-1-0", old), ("bb-1-0", now), ("cc-1-0", old), ("dd-1-0", None)], 901):
    put("thread", thread, {"repo_key": key, "id": thread, "agent": "hub", "title": f"Seeded {thread}", "created": old,
                           "updated": old, "state": "done", "finished_at": old})
    pad = os.path.join(data, "threads", key, f"{thread}.scratch")
    os.makedirs(os.path.join(pad, "target"))
    with open(os.path.join(pad, "target", "app"), "wb") as build:
        build.write(os.urandom(5_000_000))
    with open(os.path.join(pad, "notes.md"), "w", encoding="utf-8") as notes:
        notes.write("Notes\n")
    if closed is None:
        continue
    task, actor = f"t{number}", {"type": "operator"}
    put("task", task, {"id": task, "title": f"Ticket of {thread}", "repo": repo, "status": "done", "created_by": actor,
                       "created": old, "updated": closed, "threads": {"executing": {"repo": repo, "id": thread}}})
    put("task_entry", f"{task}.00000001", {"task": task, "n": 1, "at": closed, "actor": actor,
                                           "change": {"type": "status", "from": "in_review", "to": "done"}})
    if thread == "cc-1-0":
        put("task_entry", f"{task}.00000002", {"task": task, "n": 2, "at": closed, "actor": actor,
                                               "change": {"type": "comment", "text": f"The script is {pad}/target/app"}})
db.commit()
