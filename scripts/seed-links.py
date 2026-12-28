#!/usr/bin/env python3
"""Gives a fixture's demo repo branches that belong to things, for the Repos checks:

    seed-links.py HUB_DB REPO

HUB_DB is the fixture's hub.db (never a real one), which has the bot hubie, and REPO its demo
repo, on `main`. Makes, in both:

- `hub-task-ah-1-check-who-signs-in`, a bot's work in a worktree: AH-1, in review, and PR-1, open
- `signup`, the user's own thread, "Sign up", on the Linear ticket WW-9514; it follows `main`
- `dark`, the user's own chat, "Try a dark theme"
- `greeting`, merged by PR-2 for AH-2, which is done; its bot's thread is back on `main`
- `idea`, nobody's, and a chat of the user's on `main`, "Plan the demo"

Run it while nothing else changes them, then `restart` the app.
"""

import json
import os
import sqlite3
import subprocess
import sys
import time

db_path, repo = sys.argv[1:3]
if os.path.basename(repo) != "demo" or "headless" not in repo:
    sys.exit(f"seed-links.py: {repo} isn't a fixture's demo repository")
now = int(time.time())
hours = 48


def git(*args, at=repo):
    global hours
    hours -= 1
    stamp = f"@{now - hours * 3600} +0000"
    env = {**os.environ, "GIT_AUTHOR_DATE": stamp, "GIT_COMMITTER_DATE": stamp}
    return subprocess.run(["git", "-C", at, *args], check=True, capture_output=True, text=True, env=env).stdout.strip()


def commit(path, text, message, at=repo):
    with open(os.path.join(at, path), "w", encoding="utf-8") as file:
        file.write(text)
    git("add", "-A", at=at)
    git("commit", "-qm", message, at=at)
    return git("rev-parse", "HEAD", at=at)


with open(os.path.join(repo, ".git/info/exclude"), "a", encoding="utf-8") as exclude:
    exclude.write(".agent-hub/\n")
start = git("rev-parse", "HEAD")
git("checkout", "-qb", "greeting")
greeting = commit("src/greet.rs", "fn greet() {}\n", "Greet by name")
git("checkout", "-q", "main")
git("merge", "-q", "--no-ff", "-m", "Merge the greeting", "greeting")
merge = git("rev-parse", "HEAD")
git("branch", "idea")
git("checkout", "-qb", "dark")
commit("theme.txt", "dark\n", "Try darker colors")
git("checkout", "-qb", "signup", "main")
commit("src/signup.rs", "fn signup() {}\n", "Ask for a name to sign up")
git("branch", "-q", "--set-upstream-to=main", "signup")
git("checkout", "-q", "main")
work = "hub-task-ah-1-check-who-signs-in"
folder = os.path.join(repo, ".agent-hub/worktrees/task-ah-1-check-who-signs-in")
git("worktree", "add", "-q", folder, "-b", work)
login = commit("src/login.rs", "fn login() {}\n", "Check who signs in", at=folder)

key = 0xCBF29CE484222325
for byte in os.fsencode(repo):
    key = ((key ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
operator, bot = {"type": "operator"}, {"bot": "hubie"}
operator_party = {"type": "person", "id": "operator"}


def thread(id_, title, branch, who, workspace=None):
    return ("thread", id_, {
        "repo_key": f"{key:016x}", "id": id_, "agent": "hub", "title": title, "title_source": "person",
        "created": now, "updated": now, "branch": branch, "workspace": workspace, "participants": [who]})


def task(id_, title, status, worker, **more):
    return ("task", id_, {
        "id": id_, "title": title, "purpose": f"{title}.", "repo": repo, "status": status, "created_by": operator,
        "assignee": {"type": "bot", "id": "hubie"}, "created": now, "updated": now,
        "threads": {"executing": {"repo": repo, "id": worker}}, **more})


def review(id_, title, ticket, branch, base, head, path, **more):
    request = {"summary": f"{title}.", "snapshot": {
        "base": base, "head": head, "branch": branch, "base_branch": "main", "at": now,
        "files": [{"path": path, "blob": git("rev-parse", f"{head}:{path}")}]}, **more.pop("request", {})}
    return ("review", id_, {
        "id": id_, "title": title, "repo": repo, "on": {"type": "ticket", "ticket": ticket}, "created_by": operator,
        "reviewers": [{"party": operator_party}],
        "created": now, "updated": now, "request": request, **more})


rows = [
    thread("19d0000000a-1-0", "Work on AH-1", work, bot, folder),
    thread("19d0000000b-1-0", "Sign up", "signup", "operator"),
    thread("19d0000000c-1-0", "Try a dark theme", "dark", "operator"),
    thread("19d0000000d-1-0", "Work on AH-2", "main", bot),
    thread("19d0000000e-1-0", "Plan the demo", "main", "operator"),
    ("worktree_removal", "19d0000000d-1-0", {
        "thread": "19d0000000d-1-0", "folder": f"{repo}/.agent-hub/worktrees/task-ah-2", "status": "done",
        "at": now, "branch": "greeting", "auto": True}),
    task("t1", "Check who signs in", "in_review", "19d0000000a-1-0"),
    task("t2", "Greet people by name", "done", "19d0000000d-1-0"),
    task("h1", "Sign up with a name", "to_do", "19d0000000b-1-0", assignee=operator_party, remote={
        "host": "linear", "connection": "work", "id": "a1b2c3", "key": "WW-9514", "scope": "team-ww"}),
    review("r1", "Check who signs in", "t1", work, merge, login, "src/login.rs"),
    review("r2", "Greet people by name", "t2", "greeting", start, greeting, "src/greet.rs", status="closed",
           request={"merged": {"commit": merge, "subject": "Merge the greeting", "at": now}}),
    ("task_counter", "next", {"next": 3}),
    ("review_counter", "next", {"next": 3}),
    ("hosted_task_counter", "next", {"next": 2}),
]

db = sqlite3.connect(db_path, timeout=10)
with db:
    for kind, id_, body in rows:
        db.execute(
            "INSERT OR REPLACE INTO entities (kind, id, body, updated_at) VALUES (?, ?, ?, ?)",
            (kind, id_, json.dumps(body), now),
        )
        said = [{"type": "user", "text": body["title"], "attachments": []},
                {"type": "agent", "text": f"OK: {body['title']}"}] if kind == "thread" else []
        for index, item in enumerate(said):
            db.execute("INSERT OR REPLACE INTO sequences (kind, owner, idx, body) VALUES ('transcript_item', ?, ?, ?)",
                       (id_, index, json.dumps(item)))
db.close()
