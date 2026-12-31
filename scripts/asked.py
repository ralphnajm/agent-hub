#!/usr/bin/env python3
"""The id of the request the last chat to ask waits on, in a UI check's data (scripts/check-ui.sh). It differs each time."""

import os
import sqlite3
import sys

with sqlite3.connect(f"file:{os.environ['XDG']}/data/agent-hub/hub.db?mode=ro", uri=True) as db:
    asked = db.execute("SELECT json_extract(body, '$.status.asking.id') FROM sequences WHERE kind = 'transcript_item' "
                       "AND json_extract(body, '$.status.asking.id') IS NOT NULL ORDER BY owner DESC, idx DESC").fetchone()
if not asked:
    sys.exit("nothing is asked")
print(asked[0])
