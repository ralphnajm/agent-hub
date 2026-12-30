#!/usr/bin/env python3
"""Writes what the global search should find into a fixture's store, which the app reads at its next start:

    seed-search.py HUB_DB REPO

HUB_DB is the fixture's hub.db (never a real one) and REPO its repo folder. Adds a closed ticket, a
deleted one, a project and an archived project.
"""

import json
import sqlite3
import sys
import time

db_path, repo = sys.argv[1:3]
now = int(time.time())
made = {"created": now, "updated": now}
ticket = {"repo": repo, "created_by": {"type": "operator"}, **made}
rows = [
    ("task", "t1", {"id": "t1", "title": "Export the board", "status": "done", **ticket}),
    ("task", "t2", {"id": "t2", "title": "Export the list", "status": "to_do", "deleted": True, **ticket}),
    ("project", "p1", {"id": "p1", "name": "Website", "status": "started", **made}),
    ("project", "p2", {"id": "p2", "name": "Old portal", "status": "completed", "archived": True, **made}),
]

db = sqlite3.connect(db_path)
with db:
    for kind, id_, body in rows:
        db.execute(
            "INSERT OR REPLACE INTO entities (kind, id, body, updated_at) VALUES (?, ?, ?, ?)",
            (kind, id_, json.dumps(body), now),
        )
db.close()
