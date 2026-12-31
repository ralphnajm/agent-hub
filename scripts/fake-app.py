#!/usr/bin/env python3
"""A repo's app in the UI checks: a web server on $PORT, with a worker in a session of its own, as
a daemon is, whose process id it writes to `worker.pid` in its folder."""

import http.server
import os
import subprocess
import time

port = int(os.environ["PORT"])
worker = subprocess.Popen(["sleep", "300"], start_new_session=True)
with open("worker.pid", "w") as file:
    file.write(str(worker.pid))
print("\n  \033[1;32mSHOP v7.3.0\033[0m  ready in \033[1m412 ms\033[0m\n")
print(f"  ➜  Local:   \033[36mhttp://localhost:{port}/\033[0m\n", flush=True)


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, message, *args):
        print(f"\033[2m{time.strftime('%H:%M:%S')}\033[0m \033[36m[shop]\033[0m {message % args}", flush=True)


http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
