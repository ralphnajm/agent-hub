#!/usr/bin/env python3
"""The GitHub that scripts/fake-curl.sh answers for what is sent to pull request 17: GraphQL
queries and mutations by their operation names, kept in $state/github-push.json so that what
was sent is what a later read of the pull request shows (and so a send found by its marker is
not sent twice). Every mutation is logged to $state/github-mutations.jsonl and its name to
$state/fake-github.ops.

  fake-github-push.py STATE ROOT < curl-config        answers the operation in the request
  fake-github-push.py STATE ROOT pull FIXTURE         the pull request's fixture, with what was sent

Switches, files under STATE: github-merge-refuse (a merge is refused), github-merge-hold
(a merge isn't answered while it's there, for up to 20 s), github-own-refuse
(approving or requesting changes is refused as on one's own pull request), github-no-squash
(the repository doesn't allow squashing).
"""
import json
import os
import re
import sys
import time

state_dir, root = sys.argv[1], sys.argv[2]
path = os.path.join(state_dir, "github-push.json")
fixtures = os.path.join(root, "crates/ar-github/tests/fixtures")
URL = "https://github.com/fixture/demo/pull/17"
FIRST = "PRRT_first"


def load():
    try:
        with open(path) as f:
            return json.load(f)
    except OSError:
        return {"seq": 0, "comments": [], "reviews": [], "threads": [], "resolved": {}, "merged": False, "closed": False}


def save(data):
    with open(path, "w") as f:
        json.dump(data, f)


def fixture(name):
    with open(os.path.join(fixtures, name)) as f:
        return json.load(f)


def now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def me():
    return {"id": "U_ada", "login": "ada", "name": "Ada Lovelace", "url": "https://github.com/ada", "avatarUrl": None, "email": ""}


def ident(data, prefix):
    data["seq"] += 1
    return f"{prefix}_new_{data['seq']}"


def request_of(config):
    # curl's configuration quotes the body as a JSON string would be.
    for line in config.splitlines():
        if line.startswith('data = "'):
            return json.loads(json.loads('"' + line[len('data = "'):-1] + '"'))
    return {}


def thread_comments(data, tid):
    first = fixture("pull_17.json")["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"][0]
    base = first["comments"]["nodes"] if tid == FIRST else []
    mine = next((t for t in data["threads"] if t["id"] == tid), None)
    extra = []
    if tid == FIRST:
        extra = [c for c in data.get("replies", []) if c["thread"] == FIRST]
    if mine:
        extra = mine["comments"]
    return base, extra


def node(c):
    return {"id": c["id"], "url": f"{URL}#discussion_{c['id']}", "body": c["body"]}


def answer(op, variables, data, config):
    inp = variables.get("input", {})
    if op == "ReviewerAccount":
        login = variables["login"]
        return {"data": {"user": {"id": f"U_{login}"}}}
    if op == "RequestReviewer":
        assert inp["union"], "adding a reviewer must keep existing requests"
        requested = data.setdefault("requested", [])
        for user in inp["userIds"]:
            if user not in requested:
                requested.append(user)
        return {"data": {"requestReviews": {"pullRequest": {"id": "PR_demo_17"}}}}
    if op == "FindComment":
        nodes = [{"id": "IC_first", "url": URL + "#c", "body": "Ready for a second look."}] + [node(c) for c in data["comments"]]
        return {"data": {"node": {"comments": {"nodes": nodes}}}}
    if op == "AddComment":
        c = {"id": ident(data, "IC"), "body": inp["body"], "at": now()}
        data["comments"].append(c)
        return {"data": {"addComment": {"commentEdge": {"node": {"id": c["id"], "url": URL + "#issuecomment-" + c["id"]}}}}}
    if op == "FindReply":
        base, extra = thread_comments(data, variables["id"])
        return {"data": {"node": {"comments": {"nodes": [node(c) for c in base] + [node(c) for c in extra]}}}}
    if op == "AddReply":
        tid = inp["pullRequestReviewThreadId"]
        c = {"id": ident(data, "PRRC"), "body": inp["body"], "at": now(), "review": inp.get("pullRequestReviewId")}
        if tid == FIRST:
            data.setdefault("replies", []).append({**c, "thread": FIRST})
        else:
            next(t for t in data["threads"] if t["id"] == tid)["comments"].append(c)
        return {"data": {"addPullRequestReviewThreadReply": {"comment": {"id": c["id"], "url": f"{URL}#discussion_{c['id']}"}}}}
    if op == "FindReview":
        reviews = [
            {"id": r["id"], "url": f"{URL}#pullrequestreview-{r['id']}", "body": r["body"], "state": r["state"], "viewerDidAuthor": True}
            for r in data["reviews"]
        ]
        threads = []
        base, extra = thread_comments(data, FIRST)
        first_comments = [
            {"id": c["id"], "url": c["url"], "body": c["body"], "pullRequestReview": c["pullRequestReview"]} for c in base
        ] + [{**node(c), "pullRequestReview": {"id": c["review"]} if c.get("review") else None} for c in extra]
        threads.append({"id": FIRST, "path": "README.md", "comments": {"nodes": first_comments}})
        for t in data["threads"]:
            threads.append({
                "id": t["id"], "path": t["path"],
                "comments": {"nodes": [{**node(c), "pullRequestReview": {"id": c["review"]} if c.get("review") else None} for c in t["comments"]]},
            })
        return {"data": {"node": {"reviews": {"nodes": reviews}, "reviewThreads": {"nodes": threads}}}}
    if op == "AddReview":
        r = {"id": ident(data, "PRR"), "body": inp.get("body", ""), "state": "PENDING", "at": now()}
        data["reviews"].append(r)
        for t in inp.get("threads", []):
            data["threads"].append({
                "id": ident(data, "PRRT"), "path": t["path"], "line": t.get("line"), "startLine": t.get("startLine"),
                "side": t.get("side", "RIGHT"), "startSide": t.get("startSide"),
                "comments": [{"id": ident(data, "PRRC"), "body": t["body"], "at": now(), "review": r["id"]}],
            })
        return {"data": {"addPullRequestReview": {"pullRequestReview": {"id": r["id"], "url": f"{URL}#pullrequestreview-{r['id']}"}}}}
    if op == "AddThread":
        data["threads"].append({
            "id": ident(data, "PRRT"), "path": inp["path"], "line": None, "startLine": None, "side": "RIGHT", "startSide": None,
            "comments": [{"id": ident(data, "PRRC"), "body": inp["body"], "at": now(), "review": inp["pullRequestReviewId"]}],
        })
        return {"data": {"addPullRequestReviewThread": {"thread": {"id": data["threads"][-1]["id"]}}}}
    if op == "Submit":
        if inp["event"] in ("APPROVE", "REQUEST_CHANGES") and os.path.exists(os.path.join(state_dir, "github-own-refuse")):
            return {"data": {"submitPullRequestReview": None}, "errors": [{"type": "UNPROCESSABLE", "message": "Can not approve your own pull request"}]}
        r = next(r for r in data["reviews"] if r["id"] == inp["pullRequestReviewId"])
        r["state"] = {"APPROVE": "APPROVED", "REQUEST_CHANGES": "CHANGES_REQUESTED", "COMMENT": "COMMENTED"}[inp["event"]]
        r["body"] = inp.get("body", "")
        r["at"] = now()
        return {"data": {"submitPullRequestReview": {"pullRequestReview": {"id": r["id"], "url": f"{URL}#pullrequestreview-{r['id']}"}}}}
    if op == "DeleteReview":
        gone = inp["pullRequestReviewId"]
        data["reviews"] = [r for r in data["reviews"] if r["id"] != gone]
        for t in data["threads"]:
            t["comments"] = [c for c in t["comments"] if c.get("review") != gone]
        data["threads"] = [t for t in data["threads"] if t["comments"]]
        return {"data": {"deletePullRequestReview": {"clientMutationId": None}}}
    if op == "ThreadState":
        resolved = data["resolved"].get(variables["id"], variables["id"] == FIRST)
        return {"data": {"node": {"isResolved": resolved}}}
    if op in ("Resolve", "Unresolve"):
        data["resolved"][inp["threadId"]] = op == "Resolve"
        return {"data": {op.lower() + "ReviewThread": {"thread": {"id": inp["threadId"], "isResolved": op == "Resolve"}}}}
    if op == "PullState":
        squash = not os.path.exists(os.path.join(state_dir, "github-no-squash"))
        st = "MERGED" if data["merged"] else "CLOSED" if data["closed"] else "OPEN"
        return {"data": {"node": {"state": st, "merged": data["merged"], "headRefOid": "a" * 40},
                         "repository": {"squashMergeAllowed": squash, "mergeCommitAllowed": True, "rebaseMergeAllowed": True}}}
    if op == "Close":
        data["closed"] = True
        return {"data": {"closePullRequest": {"pullRequest": {"id": "PR_demo_17", "state": "CLOSED"}}}}
    if op == "Merge":
        held = time.monotonic() + 20
        while os.path.exists(os.path.join(state_dir, "github-merge-hold")) and time.monotonic() < held:
            time.sleep(0.1)
        if os.path.exists(os.path.join(state_dir, "github-merge-refuse")):
            return {"data": {"mergePullRequest": None}, "errors": [{"type": "UNPROCESSABLE", "message": "Base branch policy prohibits the merge."}]}
        data["merged"] = True
        data["merge_method"] = inp.get("mergeMethod")
        return {"data": {"mergePullRequest": {"pullRequest": {"id": "PR_demo_17", "state": "MERGED", "merged": True}}}}
    raise SystemExit(f"fake-github-push: no recorded answer for {op}")


def overlay(name):
    data = load()
    pr_doc = fixture(name)
    pr = pr_doc["data"]["repository"]["pullRequest"]
    if os.path.exists(os.path.join(state_dir, "github-reviewer-fixture")):
        # Pat is a known collaborator, but hasn't yet reviewed in this scenario.
        pat = pr["reviews"]["nodes"][0]["author"]
        pr["assignees"]["nodes"].append(pat)
        pr["reviews"]["nodes"][0]["author"] = pr["author"]
        pr["reviews"]["nodes"][0]["state"] = "COMMENTED"
    for c in data["comments"]:
        pr["comments"]["nodes"].append({"id": c["id"], "url": f"{URL}#issuecomment-{c['id']}", "body": c["body"], "author": me(), "createdAt": c["at"]})
    for r in data["reviews"]:
        if r["state"] != "PENDING":
            pr["reviews"]["nodes"].append({"id": r["id"], "url": f"{URL}#pullrequestreview-{r['id']}", "body": r["body"], "author": me(),
                                           "submittedAt": r["at"], "createdAt": r["at"], "state": r["state"]})
    opinions = [r for r in data["reviews"] if r["state"] in ("APPROVED", "CHANGES_REQUESTED")]
    if opinions:
        latest = pr.setdefault("latestOpinionatedReviews", {"nodes": []})["nodes"]
        latest[:] = [r for r in latest if r["author"]["login"] != "ada"]
        latest.append({"state": opinions[-1]["state"], "author": me()})
    if any(r["state"] != "PENDING" for r in data["reviews"]):
        requested = pr["reviewRequests"]["nodes"]
        requested[:] = [r for r in requested if r["requestedReviewer"].get("login") != "ada"]
    for user in data.get("requested", []):
        login = user.removeprefix("U_")
        person = {"id": user, "login": login, "name": "Pat Contributor" if login == "pat" else login,
                  "url": f"https://github.com/{login}", "__typename": "User"}
        pr["reviewRequests"]["nodes"].append({"requestedReviewer": person})
    states = {r["id"]: r["state"] for r in data["reviews"]}

    def comment(c):
        review = states.get(c.get("review"))
        return {"id": c["id"], "url": f"{URL}#discussion_{c['id']}", "body": c["body"], "author": me(), "createdAt": c["at"],
                "state": "PENDING" if review == "PENDING" else "SUBMITTED", "pullRequestReview": {"id": c["review"]} if c.get("review") else None}

    threads = pr["reviewThreads"]["nodes"]
    for t in threads:
        if t["id"] == FIRST:
            t["comments"]["nodes"] += [comment(c) for c in data.get("replies", [])]
        if t["id"] in data["resolved"]:
            t["isResolved"] = data["resolved"][t["id"]]
    for t in data["threads"]:
        if not any(c.get("review") is None or states.get(c["review"]) != "PENDING" for c in t["comments"]):
            continue
        threads.append({"id": t["id"], "path": t["path"], "line": t["line"], "startLine": t["startLine"], "originalLine": t["line"],
                        "originalStartLine": t["startLine"], "diffSide": t["side"], "startDiffSide": t["startSide"],
                        "isResolved": data["resolved"].get(t["id"], False), "isOutdated": False,
                        "comments": {"nodes": [comment(c) for c in t["comments"]]}})
    checks = os.path.join(state_dir, "github-checks")
    if os.path.exists(checks):
        # pending, failing or passing: a required check run of a workflow and an optional status.
        mode = open(checks).read().strip()
        run = {"pending": ("IN_PROGRESS", None), "failing": ("COMPLETED", "FAILURE"), "passing": ("COMPLETED", "SUCCESS")}[mode]
        nodes = [
            {"__typename": "CheckRun", "name": "tests", "status": run[0], "conclusion": run[1],
             "detailsUrl": "https://github.com/fixture/demo/actions/runs/1", "startedAt": "2026-12-11T12:10:00Z",
             "completedAt": None if mode == "pending" else "2026-12-11T12:12:00Z", "isRequired": True,
             "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}},
            {"__typename": "StatusContext", "context": "lint", "state": "SUCCESS", "targetUrl": "https://ci.example.test/lint",
             "description": "", "createdAt": "2026-12-11T12:11:00Z", "isRequired": False},
        ]
        rollup = {"pending": "PENDING", "failing": "FAILURE", "passing": "SUCCESS"}[mode]
        pr["statusCheckRollup"] = {"state": rollup, "contexts": {"pageInfo": {"hasNextPage": False}, "nodes": nodes}}
    if data["merged"]:
        pr["state"] = "MERGED"
        pr["mergedAt"] = now()
        pr["mergeCommit"] = {"oid": "c" * 40, "messageHeadline": pr["title"] + " (#17)"}
    elif data["closed"]:
        pr["state"] = "CLOSED"
    return pr_doc


if len(sys.argv) > 3 and sys.argv[3] == "pull":
    print(json.dumps(overlay(sys.argv[4])))
    raise SystemExit(0)

config = sys.stdin.read()
body = request_of(config)
op, variables = body.get("operationName", ""), body.get("variables", {})
data = load()
result = answer(op, variables, data, config)
save(data)
if not op.startswith("Find") and op not in ("ThreadState", "PullState", "ReviewerAccount"):
    with open(os.path.join(state_dir, "fake-github.ops"), "a") as ops:
        ops.write(f"mutation {op}\n")
    with open(os.path.join(state_dir, "github-mutations.jsonl"), "a") as log:
        log.write(json.dumps({"op": op, "variables": variables}) + "\n")
print(json.dumps(result))
