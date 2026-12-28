#!/usr/bin/env python3
"""Sets which agents are on in a UI check's fixture (scripts/check-ui.sh), for a `# setup:` line:

    ui-agents.py AGENT... [--default AGENT] [--stand-in]

AGENT is `claude`, `codex` or `hub`. Claude Code's CLI is scripts/fake-claude.py and Codex's scripts/fake-codex.py.
Agent Hub's own agent runs by its real helper, signed in to nothing, unless --stand-in has it run by
scripts/fake-hub.py, signed in to ChatGPT (Claude's sign-in is fake-claude.py's). --default makes AGENT the default
one, which `hub` is by itself when it's the only one on.
"""

import argparse
import base64
import json
import os
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("agents", nargs="+", choices=["claude", "codex", "hub"])
parser.add_argument("--default", choices=["claude", "codex", "hub"])
parser.add_argument("--stand-in", action="store_true")
args = parser.parse_args()

scripts, xdg = Path(__file__).resolve().parent, Path(os.environ["XDG"])
path = xdg / "config/agent-hub/settings.json"
settings = json.loads(path.read_text())
settings["agents"] = args.agents
settings.setdefault("agent_defaults", {})["claude"] = {"path": str(scripts / "fake-claude.py")}
if "codex" in args.agents:
    settings["agent_defaults"]["codex"] = {"path": str(scripts / "fake-codex.py")}
default = args.default or ("hub" if args.agents == ["hub"] else None)
settings.pop("default_agent", None)
if default:
    settings["default_agent"] = default
# A setting a line, for the `sed` of steps files that change more.
path.write_text("{\n" + ",\n".join(f"  {json.dumps(key)}: {json.dumps(value)}" for key, value in settings.items()) + "\n}\n")

# check-ui.sh gives the app the stand-in while this file is there.
stand_in = xdg / "state/fake-hub"
sign_in = xdg / "data/agent-hub/chatgpt-sign-in.json"
if args.stand_in:
    stand_in.touch()
    claims = base64.urlsafe_b64encode(json.dumps({"https://api.openai.com/profile": {"email": "demo@example.com"}}).encode())
    sign_in.parent.mkdir(parents=True, exist_ok=True)
    never = 4102444800000  # 2100, in milliseconds: it's never refreshed
    sign_in.write_text(json.dumps({"version": 1, "sign_in": {
        "access": f"e30.{claims.decode().rstrip('=')}.c2ln", "refresh": "none", "expires": never}}))
else:
    stand_in.unlink(missing_ok=True)
    sign_in.unlink(missing_ok=True)
