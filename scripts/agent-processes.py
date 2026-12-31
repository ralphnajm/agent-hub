#!/usr/bin/env python3
"""The processes of the agents a UI check's app started (scripts/check-ui.sh): agent-hub-acp, and the stand-ins for
Claude Code and Codex, whatever process group they're in. Those of this check alone, by their home.

    agent-processes.py some    waits until there are some, and prints them
    agent-processes.py none    waits until none is left, up to 10 s
"""

import os
import sys
import time
from pathlib import Path

PROGRAMS = (b"agent-hub-acp", b"fake-claude.py", b"fake-codex.py")
HOME = b"HOME=" + os.environ["HOME"].encode()


def running():
    found = []
    for process in Path("/proc").glob("[0-9]*"):
        try:
            command = (process / "cmdline").read_bytes()
            mine = HOME in (process / "environ").read_bytes().split(b"\0")
        except OSError:
            continue
        if mine and any(program in command for program in PROGRAMS):
            found.append(f"{process.name} {command.replace(bytes(1), b' ').decode(errors='replace')[:120]}")
    return found


wanted = sys.argv[1] == "some"
deadline = time.time() + 10
while bool(running()) != wanted:
    if time.time() > deadline:
        sys.exit(f"expected {sys.argv[1]}: {running()}")
    time.sleep(0.1)
print("\n".join(running()))
