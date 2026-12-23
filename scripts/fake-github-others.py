#!/usr/bin/env python3
"""Adds what other people attached on GitHub to pull request 17 as read from stdin: an <img> in
the description, an image in a conversation comment and a wide one in a line thread. With a
`github-others-video` file in $XDG_STATE_HOME, also a video, its address on a line of its own as
GitHub writes one."""
import json
import os
import sys

ASSET = "https://github.com/user-attachments/assets/"
answer = json.load(sys.stdin)
pr = answer["data"]["repository"]["pullRequest"]
pr["body"] += f'\n\n<img width="320" height="120" alt="Their sketch" src="{ASSET}other-sketch" />'
pr["comments"]["nodes"][0]["body"] += f"\n\n![Their shot]({ASSET}other-shot)"
thread = json.loads(json.dumps(pr["reviewThreads"]["nodes"][0]))
thread.update(id="PRRT_others", line=6, startLine=None, originalLine=6, originalStartLine=None,
              startDiffSide=None, isResolved=False)
first = thread["comments"]["nodes"][0]
first.update(id="PRRC_others", url=pr["url"] + "#comment-PRRC_others",
             body=f"Too wide?\n\n![Their wide shot]({ASSET}other-wide)")
thread["comments"]["nodes"] = [first]
pr["reviewThreads"]["nodes"].append(thread)
if os.path.exists(os.path.join(os.environ.get("XDG_STATE_HOME", ""), "github-others-video")):
    pr["comments"]["nodes"][0]["body"] += f"\n\nAnd a clip:\n\n{ASSET}other-clip"
json.dump(answer, sys.stdout)
