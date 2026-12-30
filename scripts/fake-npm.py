#!/usr/bin/env python3
"""npm for the UI checks of the add-on Claude Code needs: nothing of Anthropic's, and nothing from the network.

    fake-npm.py pin PORT DIR      makes a small stand-in for the add-on in DIR, with a pin (DIR/pin.json, for the
                                  app's AR_TEST_CLAUDE_SDK_PIN) that says it's at PORT, and takes away the one
                                  every check starts with (`seed`)
    fake-npm.py serve PORT DIR    serves it, adding a line to DIR/asked for each request. While DIR/hold is there
                                  a request waits, and while DIR/wrong is there it gets another file
    fake-npm.py seed              has the real pin's version there already, empty, so that no check fetches it
"""

import base64
import hashlib
import http.server
import io
import json
import os
import shutil
import sys
import tarfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def sdks():
    return Path(os.environ["XDG"]) / "data/agent-hub/claude-agent-sdk"


def files(package, version):
    return {"package.json": json.dumps({"name": package, "version": version}), "sdk.mjs": "export {};\n"}


def seed():
    pin = json.loads((ROOT / "adapters/claude-agent-sdk.json").read_text())
    folder = sdks() / pin["version"]
    folder.mkdir(parents=True)
    for name, text in files(pin["package"], pin["version"]).items():
        (folder / name).write_text(text)


def make_pin(port, folder):
    folder.mkdir(parents=True, exist_ok=True)
    package, version = "@anthropic-ai/claude-agent-sdk", "0.0.1"
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w:gz") as tar:
        for name, text in files(package, version).items():
            entry = tarfile.TarInfo(f"package/{name}")
            entry.size = len(text)
            tar.addfile(entry, io.BytesIO(text.encode()))
    archive = data.getvalue()
    (folder / "sdk.tgz").write_bytes(archive)
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(archive).digest()).decode()
    pin = {"package": package, "version": version, "url": f"http://127.0.0.1:{port}/sdk.tgz", "integrity": integrity}
    (folder / "pin.json").write_text(json.dumps(pin))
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


if sys.argv[1] == "seed":
    seed()
else:
    {"pin": make_pin, "serve": serve}[sys.argv[1]](int(sys.argv[2]), Path(sys.argv[3]))
