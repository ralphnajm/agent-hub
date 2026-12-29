#!/usr/bin/env python3
"""Puts bots back on the agent they ran on before everything moved to Hub (src/migrations/2026_12_29_all_work_on_hub.rs),
for going back to the build before that move. Quit Agent Hub first, and start that build after:

    back-from-hub.py ~/.local/share/agent-hub/hub.db              what it would change
    back-from-hub.py ~/.local/share/agent-hub/hub.db --write      changes it, after a copy beside it

It turns Claude Code and Codex on again, so chats nobody has written to since are theirs as before. Each bot goes back
to the session it had, whose agent doesn't know what was said on Hub since: that stays in the bot's chat, where the bot
can read it. Tickets, and chats that went on with Hub, stay on Hub, which that build runs too. The build with the move
moves it all again at its next start.
"""

import argparse
import json
import sqlite3
import time
from contextlib import closing

parser = argparse.ArgumentParser()
parser.add_argument("database")
parser.add_argument("--write", action="store_true")
args = parser.parse_args()
OLD = ("claude", "codex")

with closing(sqlite3.connect(f"file:{args.database}?mode=rw", uri=True, isolation_level=None)) as db:
    now = int(time.time())

    def row(kind, id):
        found = db.execute("SELECT body FROM entities WHERE kind = ? AND id = ?", (kind, id)).fetchone()
        return json.loads(found[0]) if found else None

    def put(kind, id, body):
        db.execute("INSERT OR REPLACE INTO entities (kind, id, body, updated_at) VALUES (?, ?, ?, ?)",
                   (kind, id, json.dumps(body, ensure_ascii=False), now))

    if args.write:
        copy = f"{args.database}.before-going-back-{now}"
        db.execute("VACUUM INTO ?", (copy,))
        print(f"Copied it to {copy}")
    # Fails while the app is writing.
    db.execute("BEGIN IMMEDIATE")
    put("settings", "agents", {"key": "agents", "value": ["claude", "codex", "hub"]})
    for id, body in db.execute("SELECT id, body FROM entities WHERE kind = 'bot'").fetchall():
        bot = json.loads(body)
        thread = row("thread", bot["thread"])
        if bot["agent"] != "hub" or not thread:
            continue
        if thread["agent"] not in OLD:
            marks = db.execute(
                "SELECT json_extract(body, '$.continued.previous') FROM sequences WHERE kind = 'transcript_item' AND "
                "owner = ? AND json_extract(body, '$.continued.previous') IS NOT NULL ORDER BY idx DESC LIMIT 1",
                (bot["thread"],)).fetchone()
            previous = json.loads(marks[0]) if marks else {}
            if previous.get("agent") not in OLD:
                continue
            thread |= {"agent": previous["agent"], "session_id": previous.get("session_id"),
                       "model": previous.get("model"), "effort": None, "checkpoint": None}
            put("thread", bot["thread"], thread)
        bot |= {"agent": thread["agent"], "model": thread.get("model"), "effort": None, "session_started": None}
        put("bot", id, bot)
        print(f"{bot['name']}: {bot['agent']}, model {bot['model']}, session {thread.get('session_id')}")
    db.execute("COMMIT" if args.write else "ROLLBACK")
