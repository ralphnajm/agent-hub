#!/usr/bin/env python3
"""npm for the UI checks of the add-on Claude Code needs, which come with the archive adapters/fetch-sdk.sh keeps in
target/ (fetched once, for `make check` too): no check reaches the network.

    fake-npm.py pin PORT DIR      puts the add-on's archive in DIR, with a pin (DIR/pin.json, for the app's
                                  AR_TEST_CLAUDE_SDK_PIN) that says it's at PORT, and takes away the one every
                                  check starts with (`seed`)
    fake-npm.py serve PORT DIR    serves it, adding a line to DIR/asked for each request. While DIR/hold is there
                                  a request waits, and while DIR/wrong is there it gets another file
    fake-npm.py seed              has the pinned version there already, so that no check fetches it
    fake-npm.py damage            has it there with a program that doesn't load
"""

import http.server
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def sdks():
    return Path(os.environ["XDG"]) / "data/agent-hub/claude-agent-sdk"


def pinned():
    return json.loads((ROOT / "adapters/claude-agent-sdk.json").read_text())


def unpacked():
    """The add-on, unpacked once for every check."""
    kept = ROOT / "target/adapters/sdk"
    folder = kept / pinned()["version"]
    if not folder.exists():
        kept.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=kept) as next_to:
            subprocess.run([ROOT / "adapters/fetch-sdk.sh", f"{next_to}/sdk"], check=True)
            try:
                os.rename(f"{next_to}/sdk", folder)
            except OSError:
                assert folder.exists()  # another check was first
    return folder


def seed():
    sdks().mkdir(parents=True)
    (sdks() / pinned()["version"]).symlink_to(unpacked())


def damage():
    folder = sdks() / pinned()["version"]
    if folder.is_symlink():
        folder.unlink()
    shutil.rmtree(folder, ignore_errors=True)
    shutil.copytree(unpacked(), folder)
    (folder / "sdk.mjs").write_text("export {};\n")


def make_pin(port, folder):
    folder.mkdir(parents=True, exist_ok=True)
    unpacked()
    shutil.copy(ROOT / f"target/adapters/sdk/{pinned()['version']}.tgz", folder / "sdk.tgz")
    (folder / "pin.json").write_text(json.dumps({**pinned(), "url": f"http://127.0.0.1:{port}/sdk.tgz"}))
    shutil.rmtree(sdks(), ignore_errors=True)


def serve(port, folder):
    class Npm(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            with open(folder / "asked", "a") as asked:
                asked.write(self.path + "\n")
            while (folder / "hold").exists():
                time.sleep(0.05)
            body = b"not it" if (folder / "wrong").exists() else (folder / "sdk.tgz").read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    http.server.ThreadingHTTPServer(("127.0.0.1", port), Npm).serve_forever()


if sys.argv[1] in ("seed", "damage"):
    {"seed": seed, "damage": damage}[sys.argv[1]]()
else:
    {"pin": make_pin, "serve": serve}[sys.argv[1]](int(sys.argv[2]), Path(sys.argv[3]))
